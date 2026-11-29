// SPDX-License-Identifier: MIT
pragma solidity =0.8.25;

import {Test} from "forge-std/Test.sol";
import {IERC3156FlashBorrower} from "@openzeppelin/contracts/interfaces/IERC3156FlashBorrower.sol";
import {DamnValuableVotes} from "src/DamnValuableVotes.sol";
import {SelfiePool} from "src/selfie/SelfiePool.sol";
import {SimpleGovernance} from "src/selfie/SimpleGovernance.sol";

contract CompliantTokenBorrower is IERC3156FlashBorrower {
    bytes32 private constant CALLBACK_SUCCESS = keccak256("ERC3156FlashBorrower.onFlashLoan");

    function borrow(address pool, address token, uint256 amount) external returns (bool ok) {
        ok = SelfiePool(pool).flashLoan(this, token, amount, "");
    }

    function onFlashLoan(address, address token, uint256 amount, uint256 fee, bytes calldata)
        external
        returns (bytes32)
    {
        DamnValuableVotes(token).approve(msg.sender, amount + fee);
        return CALLBACK_SUCCESS;
    }
}

contract Counter {
    uint256 public count;

    function increment() external payable {
        count += 1;
    }
}

contract LendingGovernanceRegression is Test {
    // Deployment parameters of the original challenge: the pool holds the majority of the
    // supply, so nobody needs prior capital to reach the governance threshold with a loan.
    uint256 internal constant TOKEN_INITIAL_SUPPLY = 2_000_000e18;
    uint256 internal constant TOKENS_IN_POOL = 1_500_000e18;
    uint256 internal constant MINORITY_STAKE = 100_000e18;

    DamnValuableVotes internal token;
    SimpleGovernance internal governance;
    SelfiePool internal pool;
    CompliantTokenBorrower internal borrower;
    address internal deployer = makeAddr("deployer");
    address internal minorityHolder = makeAddr("minorityHolder");

    function setUp() public {
        vm.startPrank(deployer);
        token = new DamnValuableVotes(TOKEN_INITIAL_SUPPLY);
        token.delegate(deployer);
        governance = new SimpleGovernance(token);
        pool = new SelfiePool(token, governance);
        token.transfer(address(pool), TOKENS_IN_POOL);
        token.transfer(minorityHolder, MINORITY_STAKE);
        vm.stopPrank();
        vm.prank(minorityHolder);
        token.delegate(minorityHolder);
        borrower = new CompliantTokenBorrower();
    }

    function test_FlashLoanIsFreeAndPoolStaysSolvent() public {
        vm.prank(minorityHolder);
        bool ok = borrower.borrow(address(pool), address(token), 100e18);

        assertTrue(ok);
        assertEq(pool.flashFee(address(token), 100e18), 0);
        assertEq(token.balanceOf(address(pool)), TOKENS_IN_POOL);
    }

    function test_UnsupportedTokenIsRejected() public {
        DamnValuableVotes other = new DamnValuableVotes(1e18);
        vm.prank(minorityHolder);
        vm.expectRevert();
        borrower.borrow(address(pool), address(other), 1e18);

        assertEq(token.balanceOf(address(pool)), TOKENS_IN_POOL);
    }

    /// @dev A separate deployment where one holder owns the whole supply: on the challenge
    ///      deployment no single account holds a majority (the pool does, via a loan).
    function _majorityGovernance() internal returns (SimpleGovernance gov, address holder) {
        DamnValuableVotes govToken = new DamnValuableVotes(1_000_000e18);
        holder = makeAddr("majorityHolder");
        govToken.delegate(holder);
        gov = new SimpleGovernance(govToken);
    }

    function test_MajorityHolderCanQueueAnActionExecutedAfterTheDelay() public {
        Counter counter = new Counter();
        vm.roll(block.number + 1); // an action is evaluated on voting power of an earlier block
        (SimpleGovernance gov, address holder) = _majorityGovernance();

        vm.prank(holder);
        uint256 actionId = gov.queueAction(address(counter), 0, abi.encodeCall(Counter.increment, ()));
        assertEq(actionId, 1);

        vm.prank(holder);
        vm.expectRevert();
        gov.executeAction(actionId);
        assertEq(counter.count(), 0, "cannot execute before the delay");

        vm.warp(block.timestamp + gov.getActionDelay() + 1);
        vm.prank(holder);
        gov.executeAction(actionId);
        assertEq(counter.count(), 1);
        assertEq(gov.getAction(actionId).executedAt, block.timestamp);
    }

    function test_MinorityHolderCannotQueueActions() public {
        Counter counter = new Counter();
        vm.roll(block.number + 1);

        vm.prank(minorityHolder);
        vm.expectRevert();
        governance.queueAction(address(counter), 0, abi.encodeCall(Counter.increment, ()));

        assertEq(governance.getActionCounter(), 1);
    }

    function test_ActionCannotTargetTheGovernanceItself() public {
        vm.roll(block.number + 1);
        (SimpleGovernance gov, address holder) = _majorityGovernance();
        vm.prank(holder);
        vm.expectRevert();
        gov.queueAction(address(gov), 0, "");
        assertEq(gov.getActionCounter(), 1);
    }

    function test_ActionCannotTargetAnEmptyAddress() public {
        vm.roll(block.number + 1);
        (SimpleGovernance gov, address holder) = _majorityGovernance();
        vm.prank(holder);
        vm.expectRevert();
        gov.queueAction(makeAddr("nobody"), 0, abi.encodeCall(Counter.increment, ()));
        assertEq(gov.getActionCounter(), 1);
    }

    function test_EmergencyExitIsReservedToGovernance() public {
        vm.prank(deployer);
        vm.expectRevert();
        pool.emergencyExit(deployer);

        vm.prank(minorityHolder);
        vm.expectRevert();
        pool.emergencyExit(minorityHolder);

        assertEq(token.balanceOf(address(pool)), TOKENS_IN_POOL);
    }
}
