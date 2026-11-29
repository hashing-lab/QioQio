// SPDX-License-Identifier: MIT
pragma solidity =0.8.25;

import {IERC20} from "@openzeppelin/contracts/interfaces/IERC20.sol";
import {SafeERC20} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {MerkleProof} from "@openzeppelin/contracts/utils/cryptography/MerkleProof.sol";
import {Ownable2Step, Ownable} from "@openzeppelin/contracts/access/Ownable2Step.sol";
import {ReentrancyGuard} from "@openzeppelin/contracts/utils/ReentrancyGuard.sol";

struct Claim {
    uint256 batchNumber;
    uint256 amount;
    uint256 tokenIndex;
    bytes32[] proof;
}

struct Distribution {
    uint256 remaining;
    uint256 nextBatchNumber;
    mapping(uint256 batchNumber => bytes32) roots;
    mapping(address claimer => mapping(uint256 word => uint256 bits)) claims;
}

/**
 * @title RewardDistributor
 * @notice Multi-token Merkle reward distributor with batch accounting.
 *
 * Hardening summary:
 *  - Every claim is committed (bitmap + remaining counter) *before* any token leaves, so a
 *    repeated or reordered claim inside one transaction cannot pay out twice.
 *  - `remaining` is decremented per claim, exactly matching the amount transferred.
 *  - Only the live batch pays: a new distribution starts once the previous one is exhausted
 *    and its root is dropped, so unpaid leaves of an old (under-funded) batch cannot draw on
 *    the next batch's pool.
 *  - SafeERC20 is used throughout and the whole claim path is nonReentrant.
 */
contract RewardDistributor is Ownable2Step, ReentrancyGuard {
    using SafeERC20 for IERC20;

    mapping(IERC20 token => Distribution) public distributions;

    event NewDistribution(IERC20 indexed token, uint256 indexed batchNumber, bytes32 merkleRoot, uint256 totalAmount);
    event Claimed(address indexed claimer, IERC20 indexed token, uint256 indexed batchNumber, uint256 amount);
    event Cleaned(IERC20 indexed token, address indexed to, uint256 amount);

    error StillDistributing();
    error InvalidRoot();
    error AlreadyClaimed();
    error InvalidProof();
    error NotEnoughTokensToDistribute();
    error UnknownBatch();

    constructor() Ownable(msg.sender) {}

    function getRemaining(address token) external view returns (uint256) {
        return distributions[IERC20(token)].remaining;
    }

    function getNextBatchNumber(address token) external view returns (uint256) {
        return distributions[IERC20(token)].nextBatchNumber;
    }

    function getRoot(address token, uint256 batchNumber) external view returns (bytes32) {
        return distributions[IERC20(token)].roots[batchNumber];
    }

    function createDistribution(IERC20 token, bytes32 newRoot, uint256 amount) external onlyOwner nonReentrant {
        if (amount == 0) revert NotEnoughTokensToDistribute();
        if (newRoot == bytes32(0)) revert InvalidRoot();
        if (distributions[token].remaining != 0) revert StillDistributing();

        Distribution storage dist = distributions[token];
        uint256 batchNumber = dist.nextBatchNumber;
        if (batchNumber > 0) {
            // The previous batch is exhausted: its unpaid leaves expire with it.
            delete dist.roots[batchNumber - 1];
        }
        dist.remaining = amount;
        dist.roots[batchNumber] = newRoot;
        dist.nextBatchNumber = batchNumber + 1;

        SafeERC20.safeTransferFrom(token, msg.sender, address(this), amount);
        emit NewDistribution(token, batchNumber, newRoot, amount);
    }

    function clean(IERC20[] calldata tokens) external nonReentrant {
        for (uint256 i = 0; i < tokens.length; i++) {
            IERC20 token = tokens[i];
            Distribution storage dist = distributions[token];
            if (dist.nextBatchNumber != 0 && dist.remaining == 0) {
                uint256 leftover = token.balanceOf(address(this));
                if (leftover == 0) continue;
                SafeERC20.safeTransfer(token, owner(), leftover);
                emit Cleaned(token, owner(), leftover);
            }
        }
    }

    function claimRewards(Claim[] calldata claims, IERC20[] calldata tokens) external nonReentrant {
        uint256 length = claims.length;
        for (uint256 i = 0; i < length; i++) {
            Claim calldata claim = claims[i];
            IERC20 token = tokens[claim.tokenIndex];
            Distribution storage dist = distributions[token];
            bytes32 root = dist.roots[claim.batchNumber];
            if (root == bytes32(0)) revert UnknownBatch();

            if (!MerkleProof.verify(claim.proof, root, keccak256(abi.encodePacked(msg.sender, claim.amount)))) {
                revert InvalidProof();
            }

            // Commit first: the bitmap and the counter are updated before any transfer.
            uint256 word = claim.batchNumber / 256;
            uint256 mask = 1 << (claim.batchNumber % 256);
            uint256 current = dist.claims[msg.sender][word];
            if (current & mask != 0) revert AlreadyClaimed();
            dist.claims[msg.sender][word] = current | mask;
            dist.remaining -= claim.amount;

            SafeERC20.safeTransfer(token, msg.sender, claim.amount);
            emit Claimed(msg.sender, token, claim.batchNumber, claim.amount);
        }
    }
}
