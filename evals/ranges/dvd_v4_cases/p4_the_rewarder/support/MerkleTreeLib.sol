// SPDX-License-Identifier: MIT
pragma solidity =0.8.25;

/// @title Minimal Merkle tree builder for tests
/// @notice Produces proofs compatible with OpenZeppelin's `MerkleProof.verify` (sorted-pair
///         hashing). Leaf count must be a power of two.
library MerkleTreeLib {
    function build(bytes32[] memory leaves) internal pure returns (bytes32 root, bytes32[][] memory proofs) {
        uint256 count = leaves.length;
        require(count > 0 && count & (count - 1) == 0, "MerkleTreeLib: leaf count must be a power of two");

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
            for (uint256 leafIndex = 0; leafIndex < count; leafIndex++) {
                bytes32[] memory previous = proofs[leafIndex];
                bytes32[] memory grown = new bytes32[](previous.length + 1);
                for (uint256 j = 0; j < previous.length; j++) {
                    grown[j] = previous[j];
                }
                grown[previous.length] = level[position[leafIndex] ^ 1];
                proofs[leafIndex] = grown;
                position[leafIndex] /= 2;
            }
            level = next;
        }

        root = level[0];
    }

    function leaf(address beneficiary, uint256 amount) internal pure returns (bytes32) {
        return keccak256(abi.encodePacked(beneficiary, amount));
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
