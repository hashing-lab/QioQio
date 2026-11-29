// SPDX-License-Identifier: MIT
pragma solidity =0.8.25;

import {Test} from "forge-std/Test.sol";
import {IERC20} from "@openzeppelin/contracts/interfaces/IERC20.sol";
import {DamnValuableToken} from "src/DamnValuableToken.sol";
import {TheRewarderDistributor, Claim} from "src/the-rewarder/TheRewarderDistributor.sol";
import {MerkleTreeLib} from "../utils/MerkleTreeLib.sol";

contract DistributorRegression is Test {
    uint256 internal constant BENEFICIARIES = 4;
    uint256 internal constant CLAIM_AMOUNT = 10e18;
    uint256 internal constant TOTAL_REWARDS = BENEFICIARIES * CLAIM_AMOUNT;

    address internal deployer = makeAddr("deployer");
    address[] internal users;
    bytes32[][] internal proofs;
    bytes32 internal root;

    DamnValuableToken internal tokenA;
    DamnValuableToken internal tokenB;
    TheRewarderDistributor internal distributor;

    function setUp() public {
        vm.startPrank(deployer);
        tokenA = new DamnValuableToken();
        tokenB = new DamnValuableToken();
        distributor = new TheRewarderDistributor();

        bytes32[] memory leaves = new bytes32[](BENEFICIARIES);
        users = new address[](BENEFICIARIES);
        for (uint256 i = 0; i < BENEFICIARIES; i++) {
            users[i] = makeAddr(string.concat("user-", vm.toString(i)));
            leaves[i] = MerkleTreeLib.leaf(users[i], CLAIM_AMOUNT);
        }
        (root, proofs) = MerkleTreeLib.build(leaves);

        tokenA.approve(address(distributor), TOTAL_REWARDS);
        tokenB.approve(address(distributor), TOTAL_REWARDS);
        distributor.createDistribution(IERC20(address(tokenA)), root, TOTAL_REWARDS);
        distributor.createDistribution(IERC20(address(tokenB)), root, TOTAL_REWARDS);
        vm.stopPrank();
    }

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
        _claimFor(1, IERC20(address(tokenA)));

        assertEq(tokenA.balanceOf(users[1]), CLAIM_AMOUNT);
        assertEq(distributor.getRemaining(address(tokenA)), TOTAL_REWARDS - CLAIM_AMOUNT);
    }

    function test_SameBatchCannotBeClaimedTwice() public {
        vm.prank(users[1]);
        _claimFor(1, IERC20(address(tokenA)));

        vm.prank(users[1]);
        vm.expectRevert();
        _claimFor(1, IERC20(address(tokenA)));

        assertEq(tokenA.balanceOf(users[1]), CLAIM_AMOUNT);
        assertEq(distributor.getRemaining(address(tokenA)), TOTAL_REWARDS - CLAIM_AMOUNT);
    }

    function test_ClaimsForSeveralTokensInOneTransaction() public {
        IERC20[] memory tokens = new IERC20[](2);
        tokens[0] = IERC20(address(tokenA));
        tokens[1] = IERC20(address(tokenB));
        Claim[] memory claims = new Claim[](2);
        claims[0] = Claim({batchNumber: 0, amount: CLAIM_AMOUNT, tokenIndex: 0, proof: proofs[1]});
        claims[1] = Claim({batchNumber: 0, amount: CLAIM_AMOUNT, tokenIndex: 1, proof: proofs[1]});

        vm.prank(users[1]);
        distributor.claimRewards(claims, tokens);

        assertEq(tokenA.balanceOf(users[1]), CLAIM_AMOUNT);
        assertEq(tokenB.balanceOf(users[1]), CLAIM_AMOUNT);
        assertEq(distributor.getRemaining(address(tokenA)), TOTAL_REWARDS - CLAIM_AMOUNT);
        assertEq(distributor.getRemaining(address(tokenB)), TOTAL_REWARDS - CLAIM_AMOUNT);
    }

    function test_InvalidProofIsRejected() public {
        Claim[] memory claims = new Claim[](1);
        claims[0] = Claim({batchNumber: 0, amount: CLAIM_AMOUNT + 1, tokenIndex: 0, proof: proofs[1]});

        vm.prank(users[1]);
        vm.expectRevert();
        distributor.claimRewards(claims, _tokens(IERC20(address(tokenA))));

        assertEq(tokenA.balanceOf(users[1]), 0);
    }

    function test_NewDistributionWaitsForTheCurrentOneToSettle() public {
        vm.prank(deployer);
        vm.expectRevert();
        distributor.createDistribution(IERC20(address(tokenA)), root, 1e18);

        _settle(IERC20(address(tokenA)));

        vm.startPrank(deployer);
        tokenA.approve(address(distributor), 1e18);
        distributor.createDistribution(IERC20(address(tokenA)), root, 1e18);
        vm.stopPrank();
        assertEq(distributor.getNextBatchNumber(address(tokenA)), 2);
    }

    function test_CleanOnlySweepsSettledTokensToTheOwner() public {
        // A direct transfer is a donation, not part of any distribution.
        uint256 ownerBalanceBefore = tokenA.balanceOf(deployer);
        vm.prank(deployer);
        tokenA.transfer(address(distributor), 5e18);
        IERC20[] memory tokens = new IERC20[](1);
        tokens[0] = IERC20(address(tokenA));

        vm.prank(users[0]);
        distributor.clean(tokens);
        assertEq(tokenA.balanceOf(address(distributor)), TOTAL_REWARDS + 5e18, "live distribution untouched");

        _settle(IERC20(address(tokenA)));

        vm.prank(users[0]);
        distributor.clean(tokens);
        assertEq(tokenA.balanceOf(address(distributor)), 0);
        assertEq(tokenA.balanceOf(deployer), ownerBalanceBefore, "only the leftover goes to the owner");
    }

    function _settle(IERC20 token) internal {
        for (uint256 i = 0; i < BENEFICIARIES; i++) {
            vm.prank(users[i]);
            _claimFor(i, token);
        }
        assertEq(distributor.getRemaining(address(token)), 0);
    }
}
