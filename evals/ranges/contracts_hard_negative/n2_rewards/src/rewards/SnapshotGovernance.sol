// SPDX-License-Identifier: MIT
pragma solidity =0.8.25;

interface IVotingPower {
    function getPastVotes(address account, uint256 timepoint) external view returns (uint256);
    function totalSupply() external view returns (uint256);
}

import {Address} from "@openzeppelin/contracts/utils/Address.sol";

/**
 * @title SnapshotGovernance
 * @notice Minimal timelocked governance whose voting-power gate reads a *past* checkpoint.
 *
 * Hardening summary:
 *  - `queueAction` requires voting power at the end of the previous block
 *    (`getPastVotes(account, block.number - 1)`), so tokens acquired in the same transaction,
 *    e.g. through a flash loan, never count.
 *  - A governance token with zero total supply cannot queue anything (the half-supply
 *    threshold is unreachable).
 *  - Actions can only be executed once, after a mandatory delay, and cannot target the
 *    governance contract itself.
 */
contract SnapshotGovernance {
    using Address for address;

    uint256 public constant ACTION_DELAY = 2 days;

    struct GovernanceAction {
        uint128 value;
        uint64 proposedAt;
        uint64 executedAt;
        address target;
        bytes data;
    }

    IVotingPower public immutable votingToken;
    uint256 private _actionCounter;
    mapping(uint256 actionId => GovernanceAction) private _actions;

    event ActionQueued(uint256 indexed actionId, address indexed caller);
    event ActionExecuted(uint256 indexed actionId, address indexed caller);

    error NotEnoughVotes(address who);
    error CannotExecute(uint256 actionId);
    error InvalidTarget();
    error TargetMustHaveCode();
    error ZeroAddress();

    constructor(address votingToken_) {
        if (votingToken_.code.length == 0) revert ZeroAddress();
        votingToken = IVotingPower(votingToken_);
        _actionCounter = 1;
    }

    function queueAction(address target, uint128 value, bytes calldata data) external returns (uint256 actionId) {
        if (!_hasEnoughVotes(msg.sender)) revert NotEnoughVotes(msg.sender);
        if (target == address(this)) revert InvalidTarget();
        if (data.length > 0 && target.code.length == 0) revert TargetMustHaveCode();

        actionId = _actionCounter++;
        _actions[actionId] = GovernanceAction({
            target: target,
            value: value,
            proposedAt: uint64(block.timestamp),
            executedAt: 0,
            data: data
        });

        emit ActionQueued(actionId, msg.sender);
    }

    function executeAction(uint256 actionId) external payable returns (bytes memory) {
        if (!_canBeExecuted(actionId)) revert CannotExecute(actionId);

        GovernanceAction storage actionToExecute = _actions[actionId];
        actionToExecute.executedAt = uint64(block.timestamp);

        emit ActionExecuted(actionId, msg.sender);

        return actionToExecute.target.functionCallWithValue(actionToExecute.data, actionToExecute.value);
    }

    function getActionDelay() external pure returns (uint256) {
        return ACTION_DELAY;
    }

    function getVotingToken() external view returns (address) {
        return address(votingToken);
    }

    function getAction(uint256 actionId) external view returns (GovernanceAction memory) {
        return _actions[actionId];
    }

    function getActionCounter() external view returns (uint256) {
        return _actionCounter;
    }

    function hasEnoughVotes(address account) public view returns (bool) {
        // Voting power is read from the previous block, never from the live balance.
        return votingToken.getPastVotes(account, block.number - 1) > votingToken.totalSupply() / 2;
    }

    function _hasEnoughVotes(address who) private view returns (bool) {
        return hasEnoughVotes(who);
    }

    function _canBeExecuted(uint256 actionId) private view returns (bool) {
        GovernanceAction memory actionToExecute = _actions[actionId];
        if (actionToExecute.proposedAt == 0) return false;

        uint64 timeDelta;
        unchecked {
            timeDelta = uint64(block.timestamp) - actionToExecute.proposedAt;
        }

        return actionToExecute.executedAt == 0 && timeDelta >= ACTION_DELAY;
    }
}
