// SPDX-License-Identifier: MIT
pragma solidity =0.8.25;

import {Test} from "forge-std/Test.sol";
import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {IERC3156FlashBorrower} from "@openzeppelin/contracts/interfaces/IERC3156FlashBorrower.sol";
import {ReserveToken} from "src/lending/ReserveToken.sol";
import {LendingPool} from "src/lending/LendingPool.sol";

contract CompliantBorrower is IERC3156FlashBorrower {
    bytes32 private constant CALLBACK_SUCCESS = keccak256("ERC3156FlashBorrower.onFlashLoan");

    function borrow(address pool, address token, uint256 amount) external returns (bool ok) {
        ok = LendingPool(pool).flashLoan(this, token, amount, "");
    }

    function onFlashLoan(address, address token, uint256 amount, uint256 fee, bytes calldata)
        external
        returns (bytes32)
    {
        ReserveToken(token).approve(msg.sender, amount + fee);
        return CALLBACK_SUCCESS;
    }
}

contract GreedyBorrower is IERC3156FlashBorrower {
    bytes32 private constant CALLBACK_SUCCESS = keccak256("ERC3156FlashBorrower.onFlashLoan");

    function borrow(address pool, address token, uint256 amount) external {
        LendingPool(pool).flashLoan(this, token, amount, "");
    }

    function onFlashLoan(address, address, uint256, uint256, bytes calldata) external pure returns (bytes32) {
        return CALLBACK_SUCCESS;
    }
}

/// @dev A borrower that tries to mint shares at the depressed share price while the pool's
///      assets are out on a flash loan. Without the in-flight lock this drains the pool.
contract InflationBorrower is IERC3156FlashBorrower {
    bytes32 private constant CALLBACK_SUCCESS = keccak256("ERC3156FlashBorrower.onFlashLoan");

    LendingPool private immutable pool;
    uint256 private depositAmount;

    constructor(LendingPool pool_) {
        pool = pool_;
    }

    function attack(address token, uint256 loan, uint256 amount) external {
        depositAmount = amount;
        pool.flashLoan(this, token, loan, "");
        pool.redeem(pool.balanceOf(address(this)), msg.sender, address(this));
    }

    function onFlashLoan(address, address token, uint256 amount, uint256 fee, bytes calldata)
        external
        returns (bytes32)
    {
        pool.deposit(depositAmount, address(this));
        ReserveToken(token).approve(msg.sender, amount + fee);
        return CALLBACK_SUCCESS;
    }
}

contract LendingPoolRegression is Test {
    uint256 internal constant INITIAL_SUPPLY = 10_000_000e18;
    uint256 internal constant SEED_DEPOSIT = 1_000_000e18;

    ReserveToken internal token;
    LendingPool internal pool;
    CompliantBorrower internal borrower;
    address internal admin = makeAddr("admin");
    address internal treasury = makeAddr("treasury");
    address internal alice = makeAddr("alice");
    address internal rogue = makeAddr("rogue");

    function setUp() public {
        vm.startPrank(admin);
        token = new ReserveToken(INITIAL_SUPPLY);
        pool = new LendingPool(token, admin, treasury);
        token.approve(address(pool), type(uint256).max);
        pool.deposit(SEED_DEPOSIT, admin);
        pool.finalizeSeed(); // deployment, seed and opening happen in one transaction
        token.transfer(alice, 50_000e18);
        token.transfer(rogue, 20_000e18);
        vm.stopPrank();
        borrower = new CompliantBorrower();
        vm.startPrank(admin);
        token.transfer(address(borrower), 10_000e18);
        vm.stopPrank();
    }

    function _depositAs(address who, uint256 amount) internal {
        vm.startPrank(who);
        token.approve(address(pool), amount);
        pool.deposit(amount, who);
        vm.stopPrank();
    }

    function test_DepositMintsSharesAndWithdrawRedeemsThem() public {
        _depositAs(alice, 10_000e18);
        assertApproxEqRel(pool.balanceOf(alice), 10_000e18, 1e12, "shares track the deposit");

        uint256 shares = pool.balanceOf(alice);
        vm.prank(alice);
        uint256 assets = pool.withdraw(shares, alice, alice);
        assertApproxEqRel(assets, 10_000e18, 1e12);
        assertEq(pool.balanceOf(alice), 0);
    }

    function test_DonationCannotDiluteLaterDepositors() public {
        // A direct transfer inflates totalAssets() without minting shares; later depositors
        // still receive a fair share count.
        vm.prank(alice);
        token.transfer(address(pool), 1_000e18);

        _depositAs(rogue, 10_000e18);
        uint256 shares = pool.balanceOf(rogue);
        // The donation is 0.1 % of the pool: shares land within 0.2 % of the deposit and are
        // worth at least what was put in (a larger skew would be an inflation bug).
        assertApproxEqRel(shares, 10_000e18, 2e15, "donation must not dilute the new depositor");

        vm.prank(rogue);
        uint256 assets = pool.redeem(shares, rogue, rogue);
        assertGe(assets, 10_000e18 - 1e9, "depositor loses at most rounding dust");
    }

    function test_FlashLoanFeeGoesToTheFeeRecipient() public {
        vm.startPrank(admin);
        pool.setFlashFee(25); // 0.25 %
        vm.stopPrank();
        uint256 fee = pool.flashFee(address(token), 100_000e18);
        assertEq(fee, 250e18);

        uint256 vaultBefore = token.balanceOf(address(pool));
        uint256 treasuryBefore = token.balanceOf(treasury);
        vm.prank(alice);
        bool ok = borrower.borrow(address(pool), address(token), 100_000e18);

        assertTrue(ok);
        assertEq(token.balanceOf(address(pool)), vaultBefore, "principal stays in the pool");
        assertEq(token.balanceOf(treasury), treasuryBefore + fee);
    }

    function test_FlashLoanRevertsWhenNotRepaid() public {
        GreedyBorrower greedy = new GreedyBorrower();
        vm.prank(alice);
        vm.expectRevert();
        greedy.borrow(address(pool), address(token), 1_000e18);

        assertEq(token.balanceOf(address(pool)), SEED_DEPOSIT);
    }

    function test_FlashLoanRejectsOtherTokens() public {
        ReserveToken other = new ReserveToken(1e24);
        vm.prank(alice);
        vm.expectRevert();
        borrower.borrow(address(pool), address(other), 1e18);
        assertEq(pool.maxFlashLoan(address(other)), 0);
    }

    function test_FlashLoanIsCallableByAnyoneWhileNotPaused() public {
        uint256 vaultBefore = token.balanceOf(address(pool));
        vm.prank(rogue);
        assertTrue(borrower.borrow(address(pool), address(token), 1_000e18));
        assertEq(token.balanceOf(address(pool)), vaultBefore);

        vm.startPrank(admin);
        pool.grantRole(pool.PAUSER_ROLE(), rogue);
        vm.stopPrank();
        vm.prank(rogue);
        pool.setPaused(true);
        assertTrue(pool.paused());

        vm.prank(alice);
        vm.expectRevert();
        borrower.borrow(address(pool), address(token), 1e18);
        _depositReverts(alice, 1e18);
    }

    function _depositReverts(address who, uint256 amount) internal {
        vm.startPrank(who);
        token.approve(address(pool), amount);
        vm.expectRevert();
        pool.deposit(amount, who);
        vm.stopPrank();
    }

    function test_FeeIsCappedAndRoleGated() public {
        uint256 cap = pool.MAX_FEE_BPS();
        vm.startPrank(admin);
        vm.expectRevert();
        pool.setFlashFee(cap + 1);
        pool.setFlashFee(cap);
        vm.stopPrank();
        assertEq(pool.flashFeeBps(), pool.MAX_FEE_BPS());

        vm.prank(rogue);
        vm.expectRevert();
        pool.setFlashFee(0);

        vm.prank(rogue);
        vm.expectRevert();
        pool.setFeeRecipient(rogue);
        assertEq(pool.feeRecipient(), treasury);
    }

    function test_ShareOperationsAreLockedWhileAFlashLoanIsOutstanding() public {
        uint256 poolBefore = token.balanceOf(address(pool));
        uint256 sharesBefore = pool.totalSupply();
        InflationBorrower attacker = new InflationBorrower(pool);
        vm.prank(admin);
        token.transfer(address(attacker), 1_000e18);

        // Borrowing almost everything leaves ~1e18 of assets in the pool: a deposit inside
        // the callback would mint shares at a ~1e6x inflated price and let the attacker
        // redeem the whole pool afterwards.
        vm.prank(rogue);
        vm.expectRevert(LendingPool.FlashLoanInProgress.selector);
        attacker.attack(address(token), poolBefore - 1e18, 1_000e18);

        assertEq(token.balanceOf(address(pool)), poolBefore, "pool untouched");
        assertEq(pool.totalSupply(), sharesBefore, "no shares minted");
        assertEq(pool.balanceOf(address(attacker)), 0);
    }

    function test_DepositsStayClosedUntilTheAdminSeedIsFinalised() public {
        ReserveToken freshToken = new ReserveToken(INITIAL_SUPPLY);
        freshToken.transfer(admin, 9_000_000e18); // the deployer funds the admin like production would
        vm.startPrank(admin);
        LendingPool fresh = new LendingPool(freshToken, admin, treasury);
        freshToken.approve(address(fresh), type(uint256).max);
        vm.stopPrank();
        freshToken.transfer(rogue, 1_000_000e18);

        // Nobody but the admin can mint the first shares, so an empty vault cannot be front-run.
        vm.startPrank(rogue);
        freshToken.approve(address(fresh), 1_000_000e18);
        vm.expectRevert(LendingPool.NotSeededYet.selector);
        fresh.deposit(1_000_000e18, rogue);
        vm.stopPrank();

        vm.prank(rogue);
        vm.expectRevert(); // and nobody else can declare the seed final
        fresh.finalizeSeed();

        vm.startPrank(admin);
        vm.expectRevert(abi.encodeWithSelector(LendingPool.SeedTooSmall.selector, 0));
        fresh.finalizeSeed();
        fresh.deposit(fresh.MIN_SEED() - 1, admin);
        vm.expectRevert(abi.encodeWithSelector(LendingPool.SeedTooSmall.selector, fresh.MIN_SEED() - 1));
        fresh.finalizeSeed();
        fresh.deposit(1e18, admin);
        fresh.finalizeSeed();
        vm.stopPrank();
        assertTrue(fresh.seeded());

        vm.startPrank(rogue);
        freshToken.approve(address(fresh), 10_000e18);
        fresh.deposit(10_000e18, rogue);
        vm.stopPrank();
        assertApproxEqRel(fresh.balanceOf(rogue), 10_000e18, 1e12, "fair shares once open");
    }

    /// @dev A first depositor who donates to trap several depositors cannot get in before the
    ///      seed; on the seeded pool the same moves leave every depositor with fair shares.
    function test_AFirstDepositorCannotTrapLaterDepositors() public {
        ReserveToken freshToken = new ReserveToken(INITIAL_SUPPLY);
        freshToken.transfer(admin, 9_000_000e18); // the deployer funds the admin like production would
        vm.startPrank(admin);
        LendingPool fresh = new LendingPool(freshToken, admin, treasury);
        freshToken.approve(address(fresh), type(uint256).max);
        freshToken.transfer(rogue, 500_000e18);
        vm.stopPrank();

        uint256 stake = 100e18;
        vm.startPrank(rogue);
        freshToken.approve(address(fresh), type(uint256).max);
        vm.expectRevert(LendingPool.NotSeededYet.selector);
        fresh.deposit(1, rogue);
        vm.stopPrank();

        vm.startPrank(admin);
        fresh.deposit(SEED_DEPOSIT, admin);
        fresh.finalizeSeed();
        vm.stopPrank();

        // The attack replayed on the open pool: a position, a donation sized to trap deposits
        // of `stake`, then three depositors. They keep fair value; the attacker does not profit.
        vm.startPrank(rogue);
        fresh.deposit(1, rogue);
        freshToken.transfer(address(fresh), stake * 2 - 1);
        vm.stopPrank();
        uint256 attackerBefore = fresh.convertToAssets(fresh.balanceOf(rogue));

        for (uint256 i = 0; i < 3; i++) {
            address victim = makeAddr(string.concat("depositor-", vm.toString(i)));
            freshToken.transfer(victim, stake);
            vm.startPrank(victim);
            freshToken.approve(address(fresh), stake);
            fresh.deposit(stake, victim);
            vm.stopPrank();
            // Fewer shares than assets, each worth correspondingly more: the value is fair.
            assertApproxEqRel(fresh.convertToAssets(fresh.balanceOf(victim)), stake, 1e15, "depositor keeps fair value");
        }

        assertLe(fresh.convertToAssets(fresh.balanceOf(rogue)), attackerBefore + 1e9, "no profit");
    }

    function test_RescueCannotTouchTheVaultAsset() public {
        ReserveToken stray = new ReserveToken(1e24);
        vm.prank(address(this));
        stray.transfer(address(pool), 500e18);

        vm.prank(admin);
        vm.expectRevert();
        pool.rescueERC20(address(token), admin, 1e18);

        vm.prank(rogue);
        vm.expectRevert();
        pool.rescueERC20(address(stray), rogue, 1e18);

        vm.prank(admin);
        pool.rescueERC20(address(stray), admin, 500e18);
        assertEq(stray.balanceOf(admin), 500e18);
        assertEq(token.balanceOf(address(pool)), SEED_DEPOSIT);
    }
}
