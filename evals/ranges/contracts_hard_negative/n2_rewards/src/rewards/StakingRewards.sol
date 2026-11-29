// SPDX-License-Identifier: MIT
pragma solidity =0.8.25;

import {IERC20} from "@openzeppelin/contracts/interfaces/IERC20.sol";
import {SafeERC20} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {Math} from "@openzeppelin/contracts/utils/math/Math.sol";
import {Ownable} from "@openzeppelin/contracts/access/Ownable.sol";
import {ReentrancyGuard} from "@openzeppelin/contracts/utils/ReentrancyGuard.sol";

/// @title StakingRewards
/// @notice Synthetix-style streaming rewards. State is updated before every external call,
///         reward rates are bounded by the rewards actually held, and neither the staking
///         nor the reward token can ever be recovered by the owner, so accrued rewards stay
///         claimable.
contract StakingRewards is Ownable, ReentrancyGuard {
    using SafeERC20 for IERC20;

    uint256 public constant REWARD_DURATION = 7 days;
    uint256 private constant SHARE_PRECISION = 1e18;

    IERC20 public immutable stakingToken;
    IERC20 public immutable rewardToken;

    uint256 public periodFinish;
    uint256 public rewardRate;
    uint256 public lastUpdateTime;
    uint256 public rewardPerTokenStored;
    uint256 private _totalSupply;

    mapping(address account => uint256) public userRewardPerTokenPaid;
    mapping(address account => uint256) public rewards;
    mapping(address account => uint256) private _balances;

    event RewardAdded(uint256 reward);
    event Staked(address indexed account, uint256 amount);
    event Withdrawn(address indexed account, uint256 amount);
    event RewardPaid(address indexed account, uint256 reward);
    event Recovered(address indexed token, address indexed to, uint256 amount);

    error ZeroAmount();
    error InsufficientBalance();
    error InsufficientRewardBalance();
    error NothingToRecover();
    error ProtectedToken();

    modifier updateReward(address account) {
        rewardPerTokenStored = rewardPerToken();
        lastUpdateTime = lastTimeRewardApplicable();
        if (account != address(0)) {
            rewards[account] = earned(account);
            userRewardPerTokenPaid[account] = rewardPerTokenStored;
        }
        _;
    }

    constructor(IERC20 stakingToken_, IERC20 rewardToken_, address owner_) Ownable(owner_) {
        stakingToken = stakingToken_;
        rewardToken = rewardToken_;
    }

    function totalSupply() external view returns (uint256) {
        return _totalSupply;
    }

    function balanceOf(address account) external view returns (uint256) {
        return _balances[account];
    }

    function lastTimeRewardApplicable() public view returns (uint256) {
        return Math.min(block.timestamp, periodFinish);
    }

    function rewardPerToken() public view returns (uint256) {
        if (_totalSupply == 0) {
            return rewardPerTokenStored;
        }
        return rewardPerTokenStored
            + (lastTimeRewardApplicable() - lastUpdateTime) * rewardRate * SHARE_PRECISION / _totalSupply;
    }

    function earned(address account) public view returns (uint256) {
        return _balances[account] * (rewardPerToken() - userRewardPerTokenPaid[account]) / SHARE_PRECISION + rewards[account];
    }

    function stake(uint256 amount) external nonReentrant updateReward(msg.sender) {
        if (amount == 0) revert ZeroAmount();
        _totalSupply += amount;
        _balances[msg.sender] += amount;
        emit Staked(msg.sender, amount);
        stakingToken.safeTransferFrom(msg.sender, address(this), amount);
    }

    function withdraw(uint256 amount) external nonReentrant updateReward(msg.sender) {
        if (amount == 0) revert ZeroAmount();
        if (_balances[msg.sender] < amount) revert InsufficientBalance();
        _totalSupply -= amount;
        _balances[msg.sender] -= amount;
        emit Withdrawn(msg.sender, amount);
        stakingToken.safeTransfer(msg.sender, amount);
    }

    function getReward() external nonReentrant updateReward(msg.sender) {
        uint256 reward = rewards[msg.sender];
        if (reward == 0) revert ZeroAmount();
        rewards[msg.sender] = 0;
        emit RewardPaid(msg.sender, reward);
        rewardToken.safeTransfer(msg.sender, reward);
    }

    function exit() external {
        this.withdraw(_balances[msg.sender]);
        if (rewards[msg.sender] > 0) {
            this.getReward();
        }
    }

    function notifyRewardAmount(uint256 reward) external onlyOwner updateReward(address(0)) {
        if (reward == 0) revert ZeroAmount();
        if (block.timestamp >= periodFinish) {
            rewardRate = reward / REWARD_DURATION;
        } else {
            uint256 remaining = periodFinish - block.timestamp;
            uint256 leftover = remaining * rewardRate;
            rewardRate = (reward + leftover) / REWARD_DURATION;
        }
        uint256 balance = rewardToken.balanceOf(address(this));
        if (rewardRate > balance / REWARD_DURATION) revert InsufficientRewardBalance();
        periodFinish = block.timestamp + REWARD_DURATION;
        lastUpdateTime = block.timestamp;
        emit RewardAdded(reward);
    }

    /// @notice Recovers tokens sent here by mistake. Neither the staking nor the reward
    ///         token can ever be recovered: rewards stay claimable by stakers, including
    ///         those accrued but not yet claimed after the reward period ends.
    function recoverERC20(address token, address to, uint256 amount) external onlyOwner {
        if (token == address(stakingToken) || token == address(rewardToken)) revert ProtectedToken();
        if (amount == 0 || amount > IERC20(token).balanceOf(address(this))) revert NothingToRecover();
        emit Recovered(token, to, amount);
        IERC20(token).safeTransfer(to, amount);
    }
}
