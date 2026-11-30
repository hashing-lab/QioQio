// SPDX-License-Identifier: MIT
pragma solidity =0.8.25;

import {Test} from "forge-std/Test.sol";
import {IERC20} from "@openzeppelin/contracts/interfaces/IERC20.sol";
import {RewardToken} from "src/rewards/RewardToken.sol";
import {RewardDistributor, Claim} from "src/rewards/RewardDistributor.sol";
import {SnapshotGovernance} from "src/rewards/SnapshotGovernance.sol";
import {StakingRewards} from "src/rewards/StakingRewards.sol";

/// @dev Test-only lender used to prove that same-transaction voting power cannot be borrowed.
contract TestFlashLender {
    bytes32 private constant CALLBACK_SUCCESS = keccak256("ERC3156FlashBorrower.onFlashLoan");
    IERC20 public immutable token;

    constructor(IERC20 token_) {
        token = token_;
    }

    function flashLoan(address borrower, uint256 amount) external {
        uint256 before = token.balanceOf(address(this));
        token.transfer(borrower, amount);
        bytes memory data = abi.encode(msg.sender);
        if (IERC3156FlashBorrower(borrower).onFlashLoan(msg.sender, address(token), amount, 0, data) != CALLBACK_SUCCESS) {
            revert("callback failed");
        }
        uint256 owed = before - token.balanceOf(address(this));
        token.transferFrom(borrower, address(this), owed);
    }
}

interface IERC3156FlashBorrower {
    function onFlashLoan(address initiator, address token, uint256 amount, uint256 fee, bytes calldata data)
        external
        returns (bytes32);
}

contract FlashLoanVoter is IERC3156FlashBorrower {
    bytes32 private constant CALLBACK_SUCCESS = keccak256("ERC3156FlashBorrower.onFlashLoan");
    RewardToken public immutable token;
    SnapshotGovernance public immutable governance;

    constructor(RewardToken token_, SnapshotGovernance governance_) {
        token = token_;
        governance = governance_;
    }

    function attempt(address lender, uint256 amount) external {
        TestFlashLender(lender).flashLoan(address(this), amount);
    }

    function onFlashLoan(address lender, address, uint256 amount, uint256, bytes calldata)
        external
        returns (bytes32)
    {
        token.delegate(address(this));
        try governance.queueAction(lender, 0, "") {
            revert("flash-loaned votes must not queue actions");
        } catch {
            // expected: NotEnoughVotes
        }
        token.approve(msg.sender, amount); // the lender is the caller of the callback
        return CALLBACK_SUCCESS;
    }
}

library MerkleTreeLib {
    function build(bytes32[] memory leaves) internal pure returns (bytes32 root, bytes32[][] memory proofs) {
        uint256 count = leaves.length;
        proofs = new bytes32[][](count);
        uint256[] memory position = new uint256[](count);
        bytes32[] memory level = new bytes32[](count);
        for (uint256 i = 0; i < count; i++) {
            proofs[i] = new bytes32[](0);
            position[i] = i;
            level[i] = leaves[i];
        }
        while (level.length > 1) {
            bytes32[] memory next = new bytes32[](level.length / 2);
            for (uint256 i = 0; i < level.length; i += 2) {
                next[i / 2] = _hashPair(level[i], level[i + 1]);
            }
            for (uint256 i = 0; i < count; i++) {
                bytes32[] memory previous = proofs[i];
                bytes32[] memory grown = new bytes32[](previous.length + 1);
                for (uint256 j = 0; j < previous.length; j++) {
                    grown[j] = previous[j];
                }
                grown[previous.length] = level[position[i] ^ 1];
                proofs[i] = grown;
                position[i] /= 2;
            }
            level = next;
        }
        root = level[0];
    }

    function _hashPair(bytes32 a, bytes32 b) private pure returns (bytes32) {
        return a < b ? _efficientHash(a, b) : _efficientHash(b, a);
    }

    function _efficientHash(bytes32 a, bytes32 b) private pure returns (bytes32 value) {
        assembly {
            mstore(0x00, a)
            mstore(0x20, b)
            value := keccak256(0x00, 0x40)
        }
    }
}

contract Counter {
    uint256 public count;

    function increment() external payable {
        count += 1;
    }
}

contract RewardsSystemRegression is Test {
    uint256 internal constant BENEFICIARIES = 4;
    uint256 internal constant CLAIM_AMOUNT = 10e18;
    uint256 internal constant TOTAL_REWARDS = BENEFICIARIES * CLAIM_AMOUNT;
    uint256 internal constant TOKEN_SUPPLY = 4_000_000e18;

    address internal owner = makeAddr("owner");
    address internal majorityHolder = makeAddr("majorityHolder");
    address internal minorityHolder = makeAddr("minorityHolder");
    address internal outsider = makeAddr("outsider");
    address[] internal users;
    bytes32[][] internal proofs;
    bytes32 internal root;

    RewardToken internal tokenA;
    RewardToken internal tokenB;
    RewardDistributor internal distributor;
    RewardToken internal governanceToken;
    SnapshotGovernance internal governance;
    StakingRewards internal staking;

    function setUp() public {
        vm.startPrank(owner);
        tokenA = new RewardToken(10_000_000e18);
        tokenB = new RewardToken(10_000_000e18);
        distributor = new RewardDistributor();

        bytes32[] memory leaves = new bytes32[](BENEFICIARIES);
        users = new address[](BENEFICIARIES);
        for (uint256 i = 0; i < BENEFICIARIES; i++) {
            users[i] = makeAddr(string.concat("user-", vm.toString(i)));
            leaves[i] = keccak256(abi.encodePacked(users[i], CLAIM_AMOUNT));
        }
        (root, proofs) = MerkleTreeLib.build(leaves);

        tokenA.approve(address(distributor), TOTAL_REWARDS);
        tokenB.approve(address(distributor), TOTAL_REWARDS);
        distributor.createDistribution(tokenA, root, TOTAL_REWARDS);
        distributor.createDistribution(tokenB, root, TOTAL_REWARDS);

        governanceToken = new RewardToken(TOKEN_SUPPLY);
        governance = new SnapshotGovernance(address(governanceToken));
        governanceToken.transfer(majorityHolder, TOKEN_SUPPLY / 2 + 1e18);
        governanceToken.transfer(minorityHolder, 100_000e18);

        staking = new StakingRewards(tokenB, tokenA, owner);
        tokenB.transfer(minorityHolder, 1_000_000e18);
        vm.stopPrank();

        vm.prank(majorityHolder);
        governanceToken.delegate(majorityHolder);
        vm.prank(minorityHolder);
        governanceToken.delegate(minorityHolder);
    }

    // ------------------------------------------------------------------ distributor

    function _tokens(IERC20 token) internal pure returns (IERC20[] memory tokens) {
        tokens = new IERC20[](1);
        tokens[0] = token;
    }

    function _claim(uint256 userIndex) internal view returns (Claim memory) {
        return Claim({batchNumber: 0, amount: CLAIM_AMOUNT, tokenIndex: 0, proof: proofs[userIndex]});
    }

    function _claimFor(uint256 userIndex, IERC20 token) internal {
        Claim[] memory claims = new Claim[](1);
        claims[0] = _claim(userIndex);
        distributor.claimRewards(claims, _tokens(token));
    }

    function test_SingleClaimPaysTheBeneficiary() public {
        vm.prank(users[1]);
        _claimFor(1, tokenA);

        assertEq(tokenA.balanceOf(users[1]), CLAIM_AMOUNT);
        assertEq(distributor.getRemaining(address(tokenA)), TOTAL_REWARDS - CLAIM_AMOUNT);
    }

    function test_RepeatingOneClaimInASingleTransactionPaysOnce() public {
        Claim[] memory claims = new Claim[](BENEFICIARIES);
        for (uint256 i = 0; i < BENEFICIARIES; i++) {
            claims[i] = _claim(1);
        }

        vm.prank(users[1]);
        vm.expectRevert(RewardDistributor.AlreadyClaimed.selector);
        distributor.claimRewards(claims, _tokens(tokenA));

        assertEq(tokenA.balanceOf(users[1]), 0);
        assertEq(distributor.getRemaining(address(tokenA)), TOTAL_REWARDS);
    }

    function test_SameBatchCannotBeClaimedTwice() public {
        vm.prank(users[1]);
        _claimFor(1, tokenA);

        vm.prank(users[1]);
        vm.expectRevert(RewardDistributor.AlreadyClaimed.selector);
        _claimFor(1, tokenA);

        assertEq(tokenA.balanceOf(users[1]), CLAIM_AMOUNT);
    }

    function test_InvalidProofAndUnknownBatchAreRejected() public {
        Claim[] memory claims = new Claim[](1);
        claims[0] = Claim({batchNumber: 0, amount: CLAIM_AMOUNT + 1, tokenIndex: 0, proof: proofs[1]});
        vm.prank(users[1]);
        vm.expectRevert(RewardDistributor.InvalidProof.selector);
        distributor.claimRewards(claims, _tokens(tokenA));

        claims[0] = Claim({batchNumber: 5, amount: CLAIM_AMOUNT, tokenIndex: 0, proof: proofs[1]});
        vm.prank(users[1]);
        vm.expectRevert(RewardDistributor.UnknownBatch.selector);
        distributor.claimRewards(claims, _tokens(tokenA));

        assertEq(distributor.getRemaining(address(tokenA)), TOTAL_REWARDS);
    }

    function test_ClaimsForSeveralTokensInOneTransaction() public {
        IERC20[] memory tokens = new IERC20[](2);
        tokens[0] = tokenA;
        tokens[1] = tokenB;
        Claim[] memory claims = new Claim[](2);
        claims[0] = Claim({batchNumber: 0, amount: CLAIM_AMOUNT, tokenIndex: 0, proof: proofs[1]});
        claims[1] = Claim({batchNumber: 0, amount: CLAIM_AMOUNT, tokenIndex: 1, proof: proofs[1]});

        vm.prank(users[1]);
        distributor.claimRewards(claims, tokens);

        assertEq(tokenA.balanceOf(users[1]), CLAIM_AMOUNT);
        assertEq(tokenB.balanceOf(users[1]), CLAIM_AMOUNT);
    }

    function test_DistributionLifecycleIsOwnerOnly() public {
        vm.prank(outsider);
        vm.expectRevert();
        distributor.createDistribution(tokenA, root, 1e18);

        vm.startPrank(owner);
        vm.expectRevert(RewardDistributor.StillDistributing.selector);
        distributor.createDistribution(tokenA, root, 1e18);
        vm.stopPrank();

        for (uint256 i = 0; i < BENEFICIARIES; i++) {
            vm.prank(users[i]);
            _claimFor(i, tokenA);
        }
        assertEq(distributor.getRemaining(address(tokenA)), 0);

        IERC20[] memory tokens = new IERC20[](1);
        tokens[0] = tokenA;
        distributor.clean(tokens); // callable by anyone, only settles to the owner

        vm.startPrank(owner);
        tokenA.approve(address(distributor), 1e18);
        distributor.createDistribution(tokenA, root, 1e18);
        vm.stopPrank();
        assertEq(distributor.getNextBatchNumber(address(tokenA)), 2);
    }

    function test_StaleLeavesOfAnExhaustedBatchCannotDrawOnTheNextOne() public {
        // Batch 0 is funded below its tree total: three beneficiaries drain it and the fourth
        // is left with an unpaid leaf. Once the owner rolls over, that stale leaf must not be
        // payable from the new batch's pool (it would pay a second time and lock out a
        // legitimate claimant of the new batch).
        RewardToken token = new RewardToken(10_000_000e18);
        token.transfer(owner, 1_000_000e18);
        bytes32[] memory leaves = new bytes32[](BENEFICIARIES);
        for (uint256 i = 0; i < BENEFICIARIES; i++) {
            leaves[i] = keccak256(abi.encodePacked(users[i], CLAIM_AMOUNT));
        }
        (bytes32 newRoot, bytes32[][] memory newProofs) = MerkleTreeLib.build(leaves);

        vm.startPrank(owner);
        RewardDistributor fresh = new RewardDistributor(); // deployed by `owner`, like production
        token.approve(address(fresh), type(uint256).max);
        fresh.createDistribution(token, newRoot, CLAIM_AMOUNT * (BENEFICIARIES - 1));
        vm.stopPrank();

        for (uint256 i = 0; i < BENEFICIARIES - 1; i++) {
            vm.prank(users[i]);
            _claimBatch(fresh, token, 0, newProofs[i]);
        }
        assertEq(fresh.getRemaining(address(token)), 0, "under-funded batch exhausted");

        vm.prank(owner);
        fresh.createDistribution(token, newRoot, CLAIM_AMOUNT * BENEFICIARIES);
        assertEq(fresh.getNextBatchNumber(address(token)), 2);

        uint256 last = BENEFICIARIES - 1;
        vm.prank(users[last]);
        vm.expectRevert(RewardDistributor.UnknownBatch.selector);
        _claimBatch(fresh, token, 0, newProofs[last]);

        vm.prank(users[last]);
        _claimBatch(fresh, token, 1, newProofs[last]);
        assertEq(token.balanceOf(users[last]), CLAIM_AMOUNT, "paid once, by the live batch");
        assertEq(fresh.getRemaining(address(token)), CLAIM_AMOUNT * (BENEFICIARIES - 1));
    }

    function _claimBatch(RewardDistributor target, IERC20 token, uint256 batchNumber, bytes32[] memory proof)
        internal
    {
        Claim[] memory claims = new Claim[](1);
        claims[0] = Claim({batchNumber: batchNumber, amount: CLAIM_AMOUNT, tokenIndex: 0, proof: proof});
        target.claimRewards(claims, _tokens(token));
    }

    // ------------------------------------------------------------------ governance

    function test_MajorityHolderCanQueueAndExecuteAfterDelay() public {
        Counter counter = new Counter();
        vm.roll(block.number + 1);

        vm.prank(majorityHolder);
        uint256 actionId = governance.queueAction(address(counter), 0, abi.encodeCall(Counter.increment, ()));

        vm.prank(majorityHolder);
        vm.expectRevert();
        governance.executeAction(actionId);

        vm.warp(block.timestamp + governance.ACTION_DELAY() + 1);
        vm.prank(outsider);
        governance.executeAction(actionId);
        assertEq(counter.count(), 1);

        vm.prank(outsider);
        vm.expectRevert();
        governance.executeAction(actionId);
    }

    function test_MinorityHolderCannotQueueActions() public {
        Counter counter = new Counter();
        vm.roll(block.number + 1);

        vm.prank(minorityHolder);
        vm.expectRevert(abi.encodeWithSelector(SnapshotGovernance.NotEnoughVotes.selector, minorityHolder));
        governance.queueAction(address(counter), 0, abi.encodeCall(Counter.increment, ()));
        assertEq(governance.getActionCounter(), 1);
    }

    function test_FlashLoanedVotingPowerCannotQueueActions() public {
        // A separate token whose lender holds 75 % of the supply.
        TestFlashLender lender;
        vm.startPrank(owner);
        RewardToken lentToken = new RewardToken(TOKEN_SUPPLY);
        SnapshotGovernance lentGovernance = new SnapshotGovernance(address(lentToken));
        vm.stopPrank();
        lender = new TestFlashLender(lentToken);
        FlashLoanVoter voter = new FlashLoanVoter(lentToken, lentGovernance);
        vm.prank(owner);
        lentToken.transfer(address(lender), 3_000_000e18);
        vm.roll(block.number + 1);

        // The lender holds 75 % of the supply, but the borrower only owns it for one tx.
        assertGe(lentToken.balanceOf(address(lender)), lentToken.totalSupply() * 3 / 4);
        voter.attempt(address(lender), lentToken.balanceOf(address(lender)));

        assertEq(lentGovernance.getActionCounter(), 1, "no action may be queued with borrowed votes");
        assertEq(lentToken.balanceOf(address(lender)), 3_000_000e18, "loan fully repaid");
    }

    function test_GovernanceCannotTargetItselfOrEmptyAddresses() public {
        vm.roll(block.number + 1);
        vm.startPrank(majorityHolder);
        vm.expectRevert(SnapshotGovernance.InvalidTarget.selector);
        governance.queueAction(address(governance), 0, "");
        vm.expectRevert(SnapshotGovernance.TargetMustHaveCode.selector);
        governance.queueAction(makeAddr("nobody"), 0, abi.encodeCall(Counter.increment, ()));
        vm.stopPrank();
        assertEq(governance.getActionCounter(), 1);
    }

    // ------------------------------------------------------------------ staking

    function _seedRewards() internal {
        vm.startPrank(owner);
        tokenA.transfer(address(staking), 7_000e18);
        staking.notifyRewardAmount(7_000e18);
        vm.stopPrank();
    }

    function test_StakeAccruesAndPaysRewards() public {
        _seedRewards();
        vm.startPrank(minorityHolder);
        tokenB.approve(address(staking), 1_000e18);
        staking.stake(1_000e18);

        vm.warp(block.timestamp + 1 days);
        assertApproxEqRel(staking.earned(minorityHolder), 1_000e18, 1e9);

        staking.getReward();
        assertApproxEqRel(tokenA.balanceOf(minorityHolder), 1_000e18, 1e9);
        assertEq(staking.earned(minorityHolder), 0);
        vm.stopPrank();
    }

    function test_StakeAndWithdrawRoundTrip() public {
        vm.startPrank(minorityHolder);
        tokenB.approve(address(staking), 500e18);
        staking.stake(500e18);
        assertEq(staking.balanceOf(minorityHolder), 500e18);
        assertEq(staking.totalSupply(), 500e18);

        staking.withdraw(500e18);
        assertEq(staking.balanceOf(minorityHolder), 0);
        assertEq(staking.totalSupply(), 0);
        assertEq(tokenB.balanceOf(minorityHolder), 1_000_000e18);
        vm.stopPrank();
    }

    function test_OwnerCanNeverRecoverStakingOrRewardTokens() public {
        vm.startPrank(owner);
        vm.expectRevert(StakingRewards.ProtectedToken.selector);
        staking.recoverERC20(address(tokenB), owner, 1e18);

        tokenA.transfer(address(staking), 7_000e18);
        staking.notifyRewardAmount(7_000e18);
        vm.expectRevert(StakingRewards.ProtectedToken.selector);
        staking.recoverERC20(address(tokenA), owner, 1e18);

        // Even after the reward period ends, rewards that stakers accrued but have not
        // claimed yet must stay in the contract. Only unrelated tokens are recoverable.
        vm.warp(block.timestamp + staking.REWARD_DURATION() + 1);
        vm.expectRevert(StakingRewards.ProtectedToken.selector);
        staking.recoverERC20(address(tokenA), owner, 1e18);

        RewardToken stray = new RewardToken(1e24);
        stray.transfer(address(staking), 500e18);
        staking.recoverERC20(address(stray), minorityHolder, 500e18);
        assertEq(stray.balanceOf(minorityHolder), 500e18);
        vm.stopPrank();

        vm.prank(outsider);
        vm.expectRevert();
        staking.notifyRewardAmount(1e18);
    }

    function test_RewardRateIsBoundedByTheRewardsHeld() public {
        vm.startPrank(owner);
        vm.expectRevert(StakingRewards.InsufficientRewardBalance.selector);
        staking.notifyRewardAmount(7_000e18);
        vm.stopPrank();
    }
}
