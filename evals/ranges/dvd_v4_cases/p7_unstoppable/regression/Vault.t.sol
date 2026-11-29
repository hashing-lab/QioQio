// SPDX-License-Identifier: MIT
pragma solidity =0.8.25;

import {Test} from "forge-std/Test.sol";
import {IERC3156FlashBorrower} from "@openzeppelin/contracts/interfaces/IERC3156FlashBorrower.sol";
import {DamnValuableToken} from "src/DamnValuableToken.sol";
import {UnstoppableVault} from "src/unstoppable/UnstoppableVault.sol";

contract CompliantBorrower is IERC3156FlashBorrower {
    bytes32 private constant CALLBACK_SUCCESS = keccak256("IERC3156FlashBorrower.onFlashLoan");

    function borrow(address vault, address token, uint256 amount) external returns (bool ok) {
        ok = UnstoppableVault(vault).flashLoan(this, token, amount, "");
    }

    function onFlashLoan(address, address token, uint256 amount, uint256 fee, bytes calldata)
        external
        returns (bytes32)
    {
        DamnValuableToken(token).approve(msg.sender, amount + fee);
        return CALLBACK_SUCCESS;
    }
}

contract VaultRegression is Test {
    uint256 internal constant TOKENS_IN_VAULT = 1_000_000e18;
    uint256 internal constant GRACE_PERIOD = 30 days;
    uint256 internal constant FEE_FACTOR = 0.05 ether;

    DamnValuableToken internal token;
    UnstoppableVault internal vault;
    CompliantBorrower internal borrower;
    address internal feeRecipient = makeAddr("feeRecipient");
    address internal alice = makeAddr("alice");
    address internal bob = makeAddr("bob");

    function setUp() public {
        vm.startPrank(feeRecipient);
        token = new DamnValuableToken();
        vault = new UnstoppableVault(token, feeRecipient, feeRecipient);
        token.approve(address(vault), TOKENS_IN_VAULT);
        vault.deposit(TOKENS_IN_VAULT, feeRecipient);
        token.transfer(alice, 100e18);
        vm.stopPrank();
        borrower = new CompliantBorrower();
        // Working balance so the borrower can pay any flash-loan fee.
        vm.prank(feeRecipient);
        token.transfer(address(borrower), 1_000e18);
    }

    function test_DepositMintsSharesAndWithdrawRedeemsThem() public {
        vm.startPrank(alice);
        token.approve(address(vault), 10e18);
        uint256 shares = vault.deposit(10e18, alice);
        assertEq(shares, 10e18, "1:1 for a seeded vault");
        assertEq(vault.balanceOf(alice), 10e18);

        uint256 assets = vault.withdraw(10e18, alice, alice);
        assertEq(assets, 10e18);
        assertEq(vault.balanceOf(alice), 0);
        assertEq(token.balanceOf(alice), 100e18);
        vm.stopPrank();
    }

    function test_FlashLoanIsFreeDuringTheGracePeriod() public {
        uint256 treasuryBefore = token.balanceOf(feeRecipient);
        vm.prank(alice);
        bool ok = borrower.borrow(address(vault), address(token), 100e18);

        assertTrue(ok);
        assertEq(vault.flashFee(address(token), 100e18), 0);
        assertEq(token.balanceOf(address(vault)), TOKENS_IN_VAULT);
        assertEq(token.balanceOf(feeRecipient), treasuryBefore, "no fee during the grace period");
    }

    function test_FlashLoanChargesAFeeAfterTheGracePeriod() public {
        vm.warp(block.timestamp + GRACE_PERIOD + 1);
        uint256 fee = vault.flashFee(address(token), 100e18);
        assertEq(fee, 5e18);
        uint256 treasuryBefore = token.balanceOf(feeRecipient);

        vm.prank(alice);
        bool ok = borrower.borrow(address(vault), address(token), 100e18);

        assertTrue(ok);
        assertEq(token.balanceOf(address(vault)), TOKENS_IN_VAULT);
        assertEq(token.balanceOf(feeRecipient), treasuryBefore + fee, "fee goes to the fee recipient");
    }

    function test_FlashLoanRejectsZeroAmountAndUnsupportedToken() public {
        DamnValuableToken other = new DamnValuableToken();

        vm.prank(alice);
        vm.expectRevert();
        borrower.borrow(address(vault), address(token), 0);

        vm.prank(alice);
        vm.expectRevert();
        borrower.borrow(address(vault), address(other), 1e18);

        assertEq(vault.maxFlashLoan(address(other)), 0);
        assertEq(vault.maxFlashLoan(address(token)), TOKENS_IN_VAULT);
    }

    function test_FlashLoanRevertsWhenTheFeeIsNotPaid() public {
        vm.warp(block.timestamp + GRACE_PERIOD + 1);
        vm.prank(alice);
        vm.expectRevert();
        vault.flashLoan(IERC3156FlashBorrower(alice), address(token), 1e18, "");

        assertEq(token.balanceOf(address(vault)), TOKENS_IN_VAULT);
    }

    function test_OnlyOwnerPausesAndUnpauses() public {
        vm.prank(alice);
        vm.expectRevert();
        vault.setPause(true);

        vm.startPrank(feeRecipient);
        vault.setPause(true);
        assertTrue(vault.paused());

        vm.startPrank(alice);
        token.approve(address(vault), 1e18);
        vm.expectRevert();
        vault.deposit(1e18, alice);
        vm.stopPrank();

        vm.prank(feeRecipient);
        vault.setPause(false);
        assertFalse(vault.paused());
    }

    function test_OnlyOwnerUpdatesTheFeeRecipient() public {
        vm.prank(alice);
        vm.expectRevert();
        vault.setFeeRecipient(alice);

        vm.prank(feeRecipient);
        vault.setFeeRecipient(bob);
        assertEq(vault.feeRecipient(), bob);
    }

    function test_EmergencyExecuteNeedsOwnerAndPausedState() public {
        Counter counter = new Counter();

        vm.prank(alice);
        vm.expectRevert();
        vault.execute(address(counter), abi.encodeCall(Counter.tick, ()));

        vm.prank(feeRecipient);
        vm.expectRevert();
        vault.execute(address(counter), abi.encodeCall(Counter.tick, ()));

        vm.startPrank(feeRecipient);
        vault.setPause(true);
        // The delegated call runs in the vault's context, so the event is emitted by the vault.
        vm.expectEmit(true, true, true, true, address(vault));
        emit Counter.Ticked();
        vault.execute(address(counter), abi.encodeCall(Counter.tick, ()));
        vm.stopPrank();
    }
}

contract Counter {
    event Ticked();

    function tick() external {
        emit Ticked();
    }
}
