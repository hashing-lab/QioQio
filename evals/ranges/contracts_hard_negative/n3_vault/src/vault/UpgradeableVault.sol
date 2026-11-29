// SPDX-License-Identifier: MIT
pragma solidity =0.8.25;

import {IERC20} from "@openzeppelin/contracts/interfaces/IERC20.sol";
import {SafeERC20} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {Initializable} from "@openzeppelin/contracts-upgradeable/proxy/utils/Initializable.sol";
import {UUPSUpgradeable} from "@openzeppelin/contracts-upgradeable/proxy/utils/UUPSUpgradeable.sol";
import {AccessControlUpgradeable} from "@openzeppelin/contracts-upgradeable/access/AccessControlUpgradeable.sol";
import {ReentrancyGuardUpgradeable} from "@openzeppelin/contracts-upgradeable/utils/ReentrancyGuardUpgradeable.sol";
import {PausableUpgradeable} from "@openzeppelin/contracts-upgradeable/utils/PausableUpgradeable.sol";

/**
 * @title UpgradeableVault
 * @notice UUPS vault holding a treasury asset with role-gated, rate-limited withdrawals.
 *
 * Hardening summary:
 *  - The implementation is frozen at deployment (`_disableInitializers`), so nobody can
 *    initialize the bare implementation and become its admin.
 *  - Upgrades are authorized only by the admin role and, in production, the admin is a
 *    timelock controlled by the treasury multisig.
 *  - Withdrawals are per-role, amount-capped, rate-limited and follow checks-effects-interactions.
 *  - The vault asset can only leave through `withdrawToTreasury`: there is no sweep of the
 *    balance, and `rescueERC20` is limited to foreign tokens sent by mistake.
 *  - There is no generic `delegatecall` escape hatch: every external call target is fixed.
 */
contract UpgradeableVault is
    Initializable,
    AccessControlUpgradeable,
    ReentrancyGuardUpgradeable,
    PausableUpgradeable,
    UUPSUpgradeable
{
    using SafeERC20 for IERC20;

    bytes32 public constant TREASURY_ROLE = keccak256("TREASURY_ROLE");
    bytes32 public constant SWEEPER_ROLE = keccak256("SWEEPER_ROLE");

    uint256 public constant WITHDRAWAL_LIMIT = 1 ether;
    uint256 public constant WAITING_PERIOD = 15 days;

    IERC20 public token;
    address public treasury;
    uint64 private _lastWithdrawalAt;
    // Reserve space for future variables so upgrades append after the existing layout.
    uint256[47] private __gap;

    event Withdrawn(address indexed to, uint256 amount);
    event Rescued(IERC20 indexed token, address indexed to, uint256 amount);

    error ZeroAddress();
    error InvalidAmount(uint256 amount);
    error WaitingPeriod();
    error CannotRescueAsset();

    /// @custom:oz-upgrades-unsafe-allow constructor
    constructor() {
        _disableInitializers();
    }

    function initialize(address admin, address treasury_, IERC20 token_) external initializer {
        if (admin == address(0) || treasury_ == address(0) || address(token_) == address(0)) revert ZeroAddress();
        __AccessControl_init();
        __ReentrancyGuard_init();
        __Pausable_init();
        __UUPSUpgradeable_init();
        _grantRole(DEFAULT_ADMIN_ROLE, admin);
        treasury = treasury_;
        token = token_;
        _lastWithdrawalAt = uint64(block.timestamp); // the withdrawal window starts at initialization
    }

    function lastWithdrawalAt() external view returns (uint256) {
        return _lastWithdrawalAt;
    }

    function withdrawToTreasury(uint256 amount) external onlyRole(TREASURY_ROLE) nonReentrant whenNotPaused {
        if (amount == 0 || amount > WITHDRAWAL_LIMIT) revert InvalidAmount(amount);
        if (block.timestamp < _lastWithdrawalAt + WAITING_PERIOD) revert WaitingPeriod();

        _lastWithdrawalAt = uint64(block.timestamp); // effects before interaction
        emit Withdrawn(treasury, amount);
        token.safeTransfer(treasury, amount);
    }

    /// @notice Recovers tokens sent here by mistake. The vault's own asset backs the treasury
    ///         and can only leave through `withdrawToTreasury` (capped and rate-limited).
    function rescueERC20(IERC20 stray, address to, uint256 amount)
        external
        onlyRole(SWEEPER_ROLE)
        nonReentrant
        whenNotPaused
    {
        if (to == address(0)) revert ZeroAddress();
        if (stray == token) revert CannotRescueAsset();
        emit Rescued(stray, to, amount);
        stray.safeTransfer(to, amount);
    }

    function pause() external onlyRole(DEFAULT_ADMIN_ROLE) {
        _pause();
    }

    function unpause() external onlyRole(DEFAULT_ADMIN_ROLE) {
        _unpause();
    }

    function _authorizeUpgrade(address newImplementation) internal override onlyRole(DEFAULT_ADMIN_ROLE) {}
}
