// SPDX-License-Identifier: MIT
pragma solidity =0.8.25;

import {IERC20} from "@openzeppelin/contracts/interfaces/IERC20.sol";
import {SafeERC20} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {Ownable2Step, Ownable} from "@openzeppelin/contracts/access/Ownable2Step.sol";
import {Pausable} from "@openzeppelin/contracts/utils/Pausable.sol";
import {ReentrancyGuard} from "@openzeppelin/contracts/utils/ReentrancyGuard.sol";
import {Safe} from "@safe-global/safe-smart-account/contracts/Safe.sol";
import {SafeProxy} from "@safe-global/safe-smart-account/contracts/proxies/SafeProxy.sol";
import {SafeProxyFactory} from "@safe-global/safe-smart-account/contracts/proxies/SafeProxyFactory.sol";
import {IProxyCreationCallback} from "@safe-global/safe-smart-account/contracts/proxies/IProxyCreationCallback.sol";

/**
 * @title WalletRegistry
 * @notice Pays a reward to a Safe wallet created for a registered beneficiary.
 *
 * Hardening summary:
 *  - The registry builds the Safe setup data itself (single beneficiary owner, threshold 1,
 *    no modules, no fallback handler). Callers only choose the beneficiary and a salt.
 *  - The factory callback only accepts the creation the registry itself submitted: the
 *    in-flight initializer hash must match, so a direct `createProxyWithCallback` with this
 *    registry as callback always reverts.
 *  - The resulting wallet state is re-verified before any reward is paid.
 */
contract WalletRegistry is IProxyCreationCallback, Ownable2Step, Pausable, ReentrancyGuard {
    using SafeERC20 for IERC20;

    uint256 public constant PAYMENT_AMOUNT = 10e18;
    uint256 public constant EXPECTED_THRESHOLD = 1;

    address public immutable singletonCopy;
    address public immutable walletFactory;
    IERC20 public immutable token;

    mapping(address => bool) public beneficiaries;
    mapping(address => address) public wallets;

    bytes32 private _pendingInitializerHash;
    address private _pendingBeneficiary;

    event BeneficiaryAdded(address indexed beneficiary);
    event BeneficiaryRemoved(address indexed beneficiary);
    event WalletCreated(address indexed beneficiary, address indexed wallet);

    error ZeroAddress();
    error NotBeneficiary(address beneficiary);
    error CallerNotFactory();
    error FakeSingletonCopy();
    error UnexpectedCreation();
    error UnexpectedInitializer();
    error UnexpectedWalletConfiguration();
    error NotEnoughFunds();

    constructor(
        address singletonCopyAddress,
        address walletFactoryAddress,
        address tokenAddress,
        address[] memory initialBeneficiaries
    ) Ownable(msg.sender) {
        if (
            singletonCopyAddress == address(0) || walletFactoryAddress == address(0) || tokenAddress == address(0)
                || singletonCopyAddress.code.length == 0 || walletFactoryAddress.code.length == 0
        ) {
            revert ZeroAddress();
        }
        singletonCopy = singletonCopyAddress;
        walletFactory = walletFactoryAddress;
        token = IERC20(tokenAddress);
        for (uint256 i = 0; i < initialBeneficiaries.length; i++) {
            beneficiaries[initialBeneficiaries[i]] = true;
            emit BeneficiaryAdded(initialBeneficiaries[i]);
        }
    }

    function addBeneficiary(address beneficiary) external onlyOwner {
        if (beneficiary == address(0)) revert ZeroAddress();
        beneficiaries[beneficiary] = true;
        emit BeneficiaryAdded(beneficiary);
    }

    function removeBeneficiary(address beneficiary) external onlyOwner {
        delete beneficiaries[beneficiary];
        emit BeneficiaryRemoved(beneficiary);
    }

    function setPaused(bool status) external onlyOwner {
        if (status) {
            _pause();
        } else {
            _unpause();
        }
    }

    /// @notice Creates a reward wallet for `beneficiary`. The configuration is fixed by the registry.
    function createWallet(address beneficiary, uint256 saltNonce) external nonReentrant whenNotPaused {
        if (!beneficiaries[beneficiary]) revert NotBeneficiary(beneficiary);

        bytes memory initializer = _buildInitializer(beneficiary);
        _pendingInitializerHash = keccak256(initializer);
        _pendingBeneficiary = beneficiary;

        SafeProxyFactory(walletFactory).createProxyWithCallback(singletonCopy, initializer, saltNonce, this);

        delete _pendingInitializerHash;
        delete _pendingBeneficiary;
    }

    function proxyCreated(SafeProxy proxy, address singleton, bytes calldata initializer, uint256)
        external
        override
    {
        bytes32 pendingHash = _pendingInitializerHash;
        if (pendingHash == bytes32(0)) revert UnexpectedCreation();
        if (msg.sender != walletFactory) revert CallerNotFactory();
        if (singleton != singletonCopy) revert FakeSingletonCopy();
        if (keccak256(initializer) != pendingHash) revert UnexpectedInitializer();

        address beneficiary = _pendingBeneficiary;
        address payable walletAddress = payable(address(proxy));

        address[] memory owners = Safe(walletAddress).getOwners();
        if (owners.length != 1 || owners[0] != beneficiary) revert UnexpectedWalletConfiguration();
        if (Safe(walletAddress).getThreshold() != EXPECTED_THRESHOLD) revert UnexpectedWalletConfiguration();
        (address[] memory modules,) = Safe(walletAddress).getModulesPaginated(address(1), 1);
        if (modules.length != 0) revert UnexpectedWalletConfiguration();
        if (_getFallbackManager(walletAddress) != address(0)) revert UnexpectedWalletConfiguration();

        if (token.balanceOf(address(this)) < PAYMENT_AMOUNT) revert NotEnoughFunds();

        beneficiaries[beneficiary] = false;
        wallets[beneficiary] = walletAddress;

        emit WalletCreated(beneficiary, walletAddress);
        token.safeTransfer(walletAddress, PAYMENT_AMOUNT);
    }

    function _buildInitializer(address beneficiary) private view returns (bytes memory) {
        address[] memory owners = new address[](1);
        owners[0] = beneficiary;
        return abi.encodeCall(
            Safe.setup,
            (owners, EXPECTED_THRESHOLD, address(0), "", address(0), address(0), 0, payable(address(0)))
        );
    }

    function _getFallbackManager(address payable wallet) private view returns (address) {
        return abi.decode(
            Safe(wallet).getStorageAt(uint256(keccak256("fallback_manager.handler.address")), 0x20),
            (address)
        );
    }
}
