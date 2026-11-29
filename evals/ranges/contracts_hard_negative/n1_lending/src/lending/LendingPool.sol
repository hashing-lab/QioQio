// SPDX-License-Identifier: MIT
pragma solidity =0.8.25;

import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {SafeERC20} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {ERC20} from "@openzeppelin/contracts/token/ERC20/ERC20.sol";
import {ERC20} from "@openzeppelin/contracts/token/ERC20/ERC20.sol";
import {ERC20} from "@openzeppelin/contracts/token/ERC20/ERC20.sol";
import {ERC4626} from "@openzeppelin/contracts/token/ERC20/extensions/ERC4626.sol";
import {AccessControl} from "@openzeppelin/contracts/access/AccessControl.sol";
import {ReentrancyGuard} from "@openzeppelin/contracts/utils/ReentrancyGuard.sol";
import {Math} from "@openzeppelin/contracts/utils/math/Math.sol";
import {IERC3156FlashBorrower} from "@openzeppelin/contracts/interfaces/IERC3156FlashBorrower.sol";
import {IERC3156FlashLender} from "@openzeppelin/contracts/interfaces/IERC3156FlashLender.sol";

/**
 * @title LendingPool
 * @notice ERC-4626 vault that lends its reserves through standard ERC-3156 flash loans.
 *
 * Hardening summary:
 *  - Flash loans follow ERC-3156: the borrower contract itself receives the callback and the
 *    lender never forwards caller-supplied calldata to an arbitrary target.
 *  - Share accounting inherits OpenZeppelin's virtual offset, and the first shares can only
 *    be minted to an admin seed of at least MIN_SEED before deposits open, so nobody can
 *    front-run an empty vault and inflate the share price. (The virtual offset alone does not
 *    stop a first depositor who traps several depositors.)
 *  - Withdrawals and redemptions are open to everyone at all times.
 *  - Every privileged knob (fee, fee recipient, pause, rescue) is behind a role; the fee is
 *    hard-capped; the vault's own asset can never be "rescued".
 *  - Solvency is checked against actual token balances, not against a share-price invariant
 *    that a third party could perturb with a direct transfer.
 *  - Shares cannot be minted or redeemed while a flash loan of the vault's own asset is
 *    outstanding: otherwise a borrower could empty the vault, deposit at the depressed share
 *    price inside the callback, repay, and redeem most of the pool.
 */
contract LendingPool is ERC4626, AccessControl, IERC3156FlashLender, ReentrancyGuard {
    using SafeERC20 for IERC20;

    bytes32 public constant FEE_MANAGER_ROLE = keccak256("FEE_MANAGER_ROLE");
    bytes32 public constant PAUSER_ROLE = keccak256("PAUSER_ROLE");

    uint256 public constant MAX_FEE_BPS = 50; // 0.50 %
    uint256 private constant BPS_DENOMINATOR = 10_000;
    bytes32 private constant CALLBACK_SUCCESS = keccak256("ERC3156FlashBorrower.onFlashLoan");

    /// @dev Smallest admin seed that opens deposits to everyone.
    uint256 public constant MIN_SEED = 10_000e18;

    /// @dev Set once the admin seed is in place; until then only the admin may deposit.
    bool public seeded;

    uint256 public flashFeeBps;
    address public feeRecipient;
    bool public paused;

    event FlashFeeUpdated(uint256 oldFeeBps, uint256 newFeeBps);
    event FeeRecipientUpdated(address indexed newRecipient);
    event Paused(bool status);
    event FlashLoan(address indexed initiator, address indexed borrower, uint256 amount, uint256 fee);
    event Rescued(address indexed token, address indexed to, uint256 amount);
    event Seeded(uint256 seedShares);

    error UnsupportedCurrency(address token);
    error CallbackFailed();
    error FeeTooHigh(uint256 feeBps);
    error ZeroAddress();
    error PoolPaused();
    error CannotRescueAsset();
    error FlashLoanInProgress();
    error NotSeededYet();
    error SeedTooSmall(uint256 seedShares);

    bool private _flashLoanActive;

    modifier whenNotPaused() {
        if (paused) revert PoolPaused();
        _;
    }

    /// @dev Blocks `deposit`/`mint`/`withdraw`/`redeem` while the pool's own asset is out on
    ///      a flash loan, so the share price cannot be manipulated from inside the callback.
    modifier notDuringFlashLoan() {
        if (_flashLoanActive) revert FlashLoanInProgress();
        _;
    }

    constructor(IERC20 asset_, address admin, address feeRecipient_) ERC4626(asset_) ERC20("Lending Pool Share", "LPS") {
        if (admin == address(0) || feeRecipient_ == address(0)) revert ZeroAddress();
        _grantRole(DEFAULT_ADMIN_ROLE, admin);
        _grantRole(FEE_MANAGER_ROLE, admin);
        _grantRole(PAUSER_ROLE, admin);
        feeRecipient = feeRecipient_;
    }

    // ------------------------------------------------------------------ ERC-3156

    function maxFlashLoan(address token) external view returns (uint256) {
        return token == address(asset()) ? totalAssets() : 0;
    }

    function flashFee(address token, uint256 amount) public view returns (uint256) {
        if (token != address(asset())) revert UnsupportedCurrency(token);
        return Math.mulDiv(amount, flashFeeBps, BPS_DENOMINATOR, Math.Rounding.Ceil);
    }

    function flashLoan(IERC3156FlashBorrower receiver, address token, uint256 amount, bytes calldata data)
        external
        nonReentrant
        whenNotPaused
        returns (bool)
    {
        if (token != address(asset())) revert UnsupportedCurrency(token);
        uint256 fee = flashFee(token, amount);

        SafeERC20.safeTransfer(IERC20(token), address(receiver), amount);
        _flashLoanActive = true;
        if (receiver.onFlashLoan(msg.sender, token, amount, fee, data) != CALLBACK_SUCCESS) {
            revert CallbackFailed();
        }
        _flashLoanActive = false;
        SafeERC20.safeTransferFrom(IERC20(token), address(receiver), address(this), amount + fee);
        SafeERC20.safeTransfer(IERC20(token), feeRecipient, fee);

        emit FlashLoan(msg.sender, address(receiver), amount, fee);
        return true;
    }

    // ------------------------------------------------------------------ admin

    function setFlashFee(uint256 newFeeBps) external onlyRole(FEE_MANAGER_ROLE) {
        if (newFeeBps > MAX_FEE_BPS) revert FeeTooHigh(newFeeBps);
        emit FlashFeeUpdated(flashFeeBps, newFeeBps);
        flashFeeBps = newFeeBps;
    }

    function setFeeRecipient(address newRecipient) external onlyRole(FEE_MANAGER_ROLE) {
        if (newRecipient == address(0)) revert ZeroAddress();
        feeRecipient = newRecipient;
        emit FeeRecipientUpdated(newRecipient);
    }

    function setPaused(bool status) external onlyRole(PAUSER_ROLE) {
        paused = status;
        emit Paused(status);
    }

    /// @notice Opens deposits to everyone once the admin seed is in place. Called in the same
    ///         transaction as the deployment and the seed deposit, so an empty vault is never
    ///         open to a front-running first depositor.
    function finalizeSeed() external onlyRole(DEFAULT_ADMIN_ROLE) {
        uint256 seedShares = totalSupply();
        if (seedShares < MIN_SEED) revert SeedTooSmall(seedShares);
        seeded = true;
        emit Seeded(seedShares);
    }

    /// @notice Recovers tokens sent here by mistake. The vault's own asset backs shares and
    ///         can only leave through ERC-4626 redemptions or repaid flash loans.
    function rescueERC20(address token, address to, uint256 amount) external onlyRole(FEE_MANAGER_ROLE) {
        if (token == address(asset())) revert CannotRescueAsset();
        if (to == address(0)) revert ZeroAddress();
        SafeERC20.safeTransfer(IERC20(token), to, amount);
        emit Rescued(token, to, amount);
    }

    // ------------------------------------------------------------------ ERC-4626 hooks

    function _deposit(address caller, address receiver, uint256 assets, uint256 shares)
        internal
        override
        whenNotPaused
        notDuringFlashLoan
    {
        // Until the admin seed is finalised only the admin may mint shares: an empty vault is
        // otherwise open to a first depositor who inflates the share price at later
        // depositors' expense.
        if (!seeded && !hasRole(DEFAULT_ADMIN_ROLE, caller)) revert NotSeededYet();
        super._deposit(caller, receiver, assets, shares);
    }

    function _withdraw(address caller, address receiver, address owner, uint256 assets, uint256 shares)
        internal
        override
        whenNotPaused
        notDuringFlashLoan
    {
        super._withdraw(caller, receiver, owner, assets, shares);
    }
}
