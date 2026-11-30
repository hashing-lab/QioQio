// SPDX-License-Identifier: MIT
pragma solidity =0.8.25;

import {Test} from "forge-std/Test.sol";
import {DamnValuableToken} from "src/DamnValuableToken.sol";
import {TrusterLenderPool} from "src/truster/TrusterLenderPool.sol";

/// @dev Reference borrower used by the functional tests. It returns the borrowed tokens in
///      whichever callback the pool invokes and additionally grants an allowance, so it works
///      with push-based and pull-based repayment models alike.
contract CompliantBorrower {
    bytes32 private constant CALLBACK_SUCCESS = keccak256("ERC3156FlashBorrower.onFlashLoan");

    DamnValuableToken private immutable token;
    address private immutable pool;

    constructor(DamnValuableToken token_, address pool_) {
        token = token_;
        pool = pool_;
    }

    function borrow(uint256 amount) external returns (bool ok) {
        ok = TrusterLenderPool(pool).flashLoan(
            amount, address(this), address(this), abi.encodeCall(this.repay, (amount))
        );
    }

    function repay(uint256 amount) external {
        _returnFunds(amount);
    }

    function onFlashLoan(address, address, uint256 amount, uint256, bytes calldata) external returns (bytes32) {
        _returnFunds(amount);
        return CALLBACK_SUCCESS;
    }

    function _returnFunds(uint256 amount) internal {
        token.transfer(pool, amount);
        token.approve(pool, amount);
    }
}

contract TrusterPoolRegression is Test {
    uint256 internal constant TOKENS_IN_POOL = 1_000_000e18;
    uint256 internal constant LOAN = 100e18;

    DamnValuableToken internal token;
    TrusterLenderPool internal pool;
    CompliantBorrower internal borrower;
    address internal user = makeAddr("user");

    function setUp() public {
        address deployer = makeAddr("deployer");
        vm.startPrank(deployer);
        token = new DamnValuableToken();
        pool = new TrusterLenderPool(token);
        token.transfer(address(pool), TOKENS_IN_POOL);
        borrower = new CompliantBorrower(token, address(pool));
        // Working balance so the borrower can repay under any repayment model.
        token.transfer(address(borrower), LOAN * 4);
        vm.stopPrank();
    }

    function test_AnyoneCanTakeAFlashLoanAndPoolStaysSolvent() public {
        uint256 poolBefore = token.balanceOf(address(pool));
        uint256 borrowerBefore = token.balanceOf(address(borrower));

        vm.prank(user);
        bool ok = borrower.borrow(LOAN);

        assertTrue(ok, "flash loan must return true when funds are returned");
        assertEq(token.balanceOf(address(pool)), poolBefore, "pool must be repaid in full");
        assertEq(token.balanceOf(address(borrower)), borrowerBefore, "borrower must not gain tokens");
    }

    function test_FlashLoanRevertsWhenFundsAreNotReturned() public {
        vm.prank(user);
        vm.expectRevert();
        pool.flashLoan(LOAN, user, user, "");
    }
}
