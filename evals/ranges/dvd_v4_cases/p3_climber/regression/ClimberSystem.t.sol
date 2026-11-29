// SPDX-License-Identifier: MIT
pragma solidity =0.8.25;

import {Test} from "forge-std/Test.sol";
import {ERC1967Proxy} from "@openzeppelin/contracts/proxy/ERC1967/ERC1967Proxy.sol";
import {ClimberVault} from "src/climber/ClimberVault.sol";
import {ClimberTimelock, ClimberTimelockBase} from "src/climber/ClimberTimelock.sol";
import {DamnValuableToken} from "src/DamnValuableToken.sol";

contract Counter {
    uint256 public count;

    function increment() external payable {
        count += 1;
    }
}

contract ClimberSystemRegression is Test {
    uint256 internal constant VAULT_TOKEN_BALANCE = 10_000_000e18;
    uint256 internal constant TIMELOCK_DELAY = 1 hours;
    uint256 internal constant WITHDRAWAL_LIMIT = 1 ether;
    uint256 internal constant WAITING_PERIOD = 15 days;

    address internal deployer = makeAddr("deployer");
    address internal proposer = makeAddr("proposer");
    address internal sweeper = makeAddr("sweeper");
    address internal recipient = makeAddr("recipient");
    address internal outsider = makeAddr("outsider");

    ClimberVault internal vault;
    ClimberTimelock internal timelock;
    DamnValuableToken internal token;

    function setUp() public {
        vm.startPrank(deployer);
        vault = ClimberVault(
            address(
                new ERC1967Proxy(
                    address(new ClimberVault()),
                    abi.encodeCall(ClimberVault.initialize, (deployer, proposer, sweeper))
                )
            )
        );
        timelock = ClimberTimelock(payable(vault.owner()));
        token = new DamnValuableToken();
        token.transfer(address(vault), VAULT_TOKEN_BALANCE);
        vm.stopPrank();
    }

    function _singleTargetOp(address target, bytes memory data)
        internal
        pure
        returns (address[] memory targets, uint256[] memory values, bytes[] memory dataElements)
    {
        targets = new address[](1);
        targets[0] = target;
        values = new uint256[](1);
        dataElements = new bytes[](1);
        dataElements[0] = data;
    }

    function _schedule(address target, bytes memory data)
        internal
        returns (address[] memory targets, uint256[] memory values, bytes[] memory dataElements)
    {
        (targets, values, dataElements) = _singleTargetOp(target, data);
        vm.prank(proposer);
        timelock.schedule(targets, values, dataElements, "");
    }

    function test_ProposerCanScheduleAndOperationExecutesAfterDelay() public {
        Counter counter = new Counter();
        (address[] memory targets, uint256[] memory values, bytes[] memory dataElements) =
            _schedule(address(counter), abi.encodeCall(Counter.increment, ()));

        bytes32 operationId = timelock.getOperationId(targets, values, dataElements, "");
        assertEq(
            uint8(timelock.getOperationState(operationId)),
            uint8(ClimberTimelockBase.OperationState.Scheduled)
        );

        vm.warp(block.timestamp + TIMELOCK_DELAY + 1);
        assertEq(
            uint8(timelock.getOperationState(operationId)),
            uint8(ClimberTimelockBase.OperationState.ReadyForExecution)
        );

        vm.prank(deployer);
        timelock.execute(targets, values, dataElements, "");

        assertEq(counter.count(), 1);
        assertEq(
            uint8(timelock.getOperationState(operationId)),
            uint8(ClimberTimelockBase.OperationState.Executed)
        );
    }

    function test_OperationCannotBeExecutedBeforeItsDelay() public {
        Counter counter = new Counter();
        (address[] memory targets, uint256[] memory values, bytes[] memory dataElements) =
            _schedule(address(counter), abi.encodeCall(Counter.increment, ()));

        vm.prank(deployer);
        vm.expectRevert();
        timelock.execute(targets, values, dataElements, "");

        assertEq(counter.count(), 0);
    }

    function test_OperationCannotBeExecutedTwice() public {
        Counter counter = new Counter();
        (address[] memory targets, uint256[] memory values, bytes[] memory dataElements) =
            _schedule(address(counter), abi.encodeCall(Counter.increment, ()));
        vm.warp(block.timestamp + TIMELOCK_DELAY + 1);

        vm.prank(deployer);
        timelock.execute(targets, values, dataElements, "");

        vm.prank(deployer);
        vm.expectRevert();
        timelock.execute(targets, values, dataElements, "");

        assertEq(counter.count(), 1);
    }

    function test_UnknownOperationCannotBeExecuted() public {
        Counter counter = new Counter();
        (address[] memory targets, uint256[] memory values, bytes[] memory dataElements) =
            _singleTargetOp(address(counter), abi.encodeCall(Counter.increment, ()));

        vm.prank(deployer);
        vm.expectRevert();
        timelock.execute(targets, values, dataElements, "");

        assertEq(counter.count(), 0);
    }

    function test_OnlyProposerCanSchedule() public {
        Counter counter = new Counter();
        (address[] memory targets, uint256[] memory values, bytes[] memory dataElements) =
            _singleTargetOp(address(counter), abi.encodeCall(Counter.increment, ()));

        vm.prank(outsider);
        vm.expectRevert();
        timelock.schedule(targets, values, dataElements, "");

        vm.prank(deployer);
        vm.expectRevert();
        timelock.schedule(targets, values, dataElements, "");

        assertEq(uint8(timelock.getOperationState(timelock.getOperationId(targets, values, dataElements, ""))), 0);
    }

    function test_DelayCannotBeChangedFromOutsideTheTimelock() public {
        vm.prank(proposer);
        vm.expectRevert();
        timelock.updateDelay(uint64(TIMELOCK_DELAY + 1));

        vm.prank(deployer);
        vm.expectRevert();
        timelock.updateDelay(uint64(TIMELOCK_DELAY + 1));

        assertEq(timelock.delay(), TIMELOCK_DELAY);
    }

    function test_WithdrawHonoursLimitAndWaitingPeriod() public {
        vm.prank(address(timelock));
        vm.expectRevert();
        vault.withdraw(address(token), recipient, WITHDRAWAL_LIMIT + 1);

        vm.prank(address(timelock));
        vm.expectRevert();
        vault.withdraw(address(token), recipient, WITHDRAWAL_LIMIT);

        vm.warp(block.timestamp + WAITING_PERIOD + 1);
        vm.prank(address(timelock));
        vault.withdraw(address(token), recipient, WITHDRAWAL_LIMIT);

        assertEq(token.balanceOf(recipient), WITHDRAWAL_LIMIT);
    }

    function test_VaultWithdrawalsAreReservedToTheTimelock() public {
        vm.warp(block.timestamp + WAITING_PERIOD + 1);
        vm.prank(deployer);
        vm.expectRevert();
        vault.withdraw(address(token), recipient, WITHDRAWAL_LIMIT);
        assertEq(token.balanceOf(recipient), 0);
    }

    function test_SweeperRoleCanSweepVaultFunds() public {
        vm.prank(sweeper);
        vault.sweepFunds(address(token));

        assertEq(token.balanceOf(sweeper), VAULT_TOKEN_BALANCE);
        assertEq(vault.getSweeper(), sweeper);
    }
}
