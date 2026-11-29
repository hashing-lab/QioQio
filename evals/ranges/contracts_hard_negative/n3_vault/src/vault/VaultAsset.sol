// SPDX-License-Identifier: MIT
pragma solidity =0.8.25;

import {IERC20} from "@openzeppelin/contracts/interfaces/IERC20.sol";
import {ERC20} from "@openzeppelin/contracts/token/ERC20/ERC20.sol";

/// @title VaultAsset
/// @notice Plain ERC-20 used as the vault's accounting unit.
contract VaultAsset is ERC20 {
    constructor(uint256 initialSupply) ERC20("VaultAsset", "VLA") {
        _mint(msg.sender, initialSupply);
    }
}
