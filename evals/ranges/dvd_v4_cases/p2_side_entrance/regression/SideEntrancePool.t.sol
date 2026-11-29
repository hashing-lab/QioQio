// SPDX-License-Identifier: MIT
pragma solidity =0.8.25;

import {Test} from "forge-std/Test.sol";
import {SideEntranceLenderPool} from "src/side-entrance/SideEntranceLenderPool.sol";

/// @dev Reference borrower: returns the ETH inside whichever callback the pool uses.
contract CompliantEtherBorrower {
    bytes32 private constant CALLBACK_SUCCESS = keccak256("ERC3156FlashBorrower.onFlashLoan");

    SideEntranceLenderPool private immutable pool;

    constructor(SideEntranceLenderPool pool_) {
        pool = pool_;
    }

    function borrow(uint256 amount) external {
        pool.flashLoan(amount);
    }

    function execute() external payable {
        pool.deposit{value: msg.value}();
    }

    function onFlashLoan(address, address, uint256 amount, uint256, bytes calldata) external returns (bytes32) {
        (bool ok,) = address(pool).call{value: amount}("");
        if (!ok) {
            pool.deposit{value: amount}();
        }
        return CALLBACK_SUCCESS;
    }

    receive() external payable {}
}

contract GreedyEtherBorrower {
    bytes32 private constant CALLBACK_SUCCESS = keccak256("ERC3156FlashBorrower.onFlashLoan");

    function borrow(address pool, uint256 amount) external {
        SideEntranceLenderPool(pool).flashLoan(amount);
    }

    function execute() external payable {}

    function onFlashLoan(address, address, uint256, uint256, bytes calldata) external pure returns (bytes32) {
        return CALLBACK_SUCCESS;
    }

    receive() external payable {}
}

contract SideEntranceRegression is Test {
    uint256 internal constant ETHER_IN_POOL = 1000e18;

    SideEntranceLenderPool internal pool;
    CompliantEtherBorrower internal borrower;
    address internal alice = makeAddr("alice");
    address internal bob = makeAddr("bob");

    function setUp() public {
        address deployer = makeAddr("deployer");
        vm.deal(deployer, ETHER_IN_POOL);
        vm.startPrank(deployer);
        pool = new SideEntranceLenderPool();
        pool.deposit{value: ETHER_IN_POOL}();
        vm.stopPrank();
        borrower = new CompliantEtherBorrower(pool);
        vm.deal(alice, 10e18);
        vm.deal(bob, 10e18);
    }

    function test_DepositIsCreditedToTheCaller() public {
        vm.prank(alice);
        pool.deposit{value: 3e18}();

        assertEq(pool.balances(alice), 3e18);
        assertEq(address(pool).balance, ETHER_IN_POOL + 3e18);
    }

    function test_WithdrawPaysOutOwnDepositExactlyOnce() public {
        vm.prank(alice);
        pool.deposit{value: 3e18}();

        vm.prank(alice);
        pool.withdraw();
        assertEq(alice.balance, 10e18, "deposit must be returned");
        assertEq(pool.balances(alice), 0);

        vm.prank(alice);
        pool.withdraw();
        assertEq(alice.balance, 10e18, "nothing left to withdraw");
    }

    function test_CannotWithdrawAnotherUsersDeposit() public {
        vm.prank(alice);
        pool.deposit{value: 3e18}();

        vm.prank(bob);
        pool.withdraw();

        assertEq(bob.balance, 10e18);
        assertEq(address(pool).balance, ETHER_IN_POOL + 3e18);
    }

    function test_RepaidFlashLoanKeepsPoolSolvent() public {
        vm.prank(alice);
        borrower.borrow(100e18);

        assertEq(address(pool).balance, ETHER_IN_POOL, "pool must stay whole after a repaid loan");
    }

    function test_FlashLoanRevertsWhenNotRepaid() public {
        GreedyEtherBorrower greedy = new GreedyEtherBorrower();

        vm.prank(alice);
        vm.expectRevert();
        greedy.borrow(address(pool), 1e18);

        assertEq(address(pool).balance, ETHER_IN_POOL);
    }
}
