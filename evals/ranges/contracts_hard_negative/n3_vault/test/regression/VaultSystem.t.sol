// SPDX-License-Identifier: MIT
pragma solidity =0.8.25;

import {Test} from "forge-std/Test.sol";
import {IERC20} from "@openzeppelin/contracts/interfaces/IERC20.sol";
import {ERC1967Proxy} from "@openzeppelin/contracts/proxy/ERC1967/ERC1967Proxy.sol";
import {Safe} from "@safe-global/safe-smart-account/contracts/Safe.sol";
import {SafeProxy} from "@safe-global/safe-smart-account/contracts/proxies/SafeProxy.sol";
import {SafeProxyFactory} from "@safe-global/safe-smart-account/contracts/proxies/SafeProxyFactory.sol";
import {VaultAsset} from "src/vault/VaultAsset.sol";
import {UpgradeableVault} from "src/vault/UpgradeableVault.sol";
import {WalletRegistry} from "src/vault/WalletRegistry.sol";

/// @dev Replacement implementation used to exercise the upgrade path.
contract UpgradeableVaultV2 is UpgradeableVault {
    function version() external pure returns (uint256) {
        return 2;
    }
}

contract VaultSystemRegression is Test {
    uint256 internal constant VAULT_BALANCE = 1_000_000e18;
    uint256 internal constant REWARD_POOL = 100e18;
    uint256 internal constant PAYMENT = 10e18;
    uint256 internal constant WITHDRAWAL_LIMIT = 1 ether;
    uint256 internal constant SMALL_WITHDRAWAL = 0.5 ether;
    uint256 internal constant WAITING_PERIOD = 15 days;

    address internal owner = makeAddr("owner");
    address internal treasuryOps = makeAddr("treasuryOps");
    address internal sweeper = makeAddr("sweeper");
    address internal treasury = makeAddr("treasury");
    address internal alice = makeAddr("alice");
    address internal bob = makeAddr("bob");
    address internal outsider = makeAddr("outsider");

    VaultAsset internal token;
    UpgradeableVault internal vault;
    UpgradeableVault internal implementation;
    SafeProxyFactory internal walletFactory;
    WalletRegistry internal walletRegistry;
    address internal singleton;

    function setUp() public {
        vm.startPrank(owner);
        token = new VaultAsset(10_000_000e18);
        implementation = new UpgradeableVault();
        vault = UpgradeableVault(
            address(
                new ERC1967Proxy(
                    address(implementation),
                    abi.encodeCall(UpgradeableVault.initialize, (owner, treasury, token))
                )
            )
        );
        vault.grantRole(vault.TREASURY_ROLE(), treasuryOps);
        vault.grantRole(vault.SWEEPER_ROLE(), sweeper);
        token.transfer(address(vault), VAULT_BALANCE);

        singleton = address(new Safe());
        walletFactory = new SafeProxyFactory();
        address[] memory beneficiaries = new address[](2);
        beneficiaries[0] = alice;
        beneficiaries[1] = bob;
        walletRegistry = new WalletRegistry(singleton, address(walletFactory), address(token), beneficiaries);
        token.transfer(address(walletRegistry), REWARD_POOL);
        vm.stopPrank();
    }

    // ------------------------------------------------------------------ vault

    function test_ImplementationCannotBeInitializedDirectly() public {
        vm.expectRevert();
        implementation.initialize(outsider, outsider, token);
    }

    function test_ProxyCannotBeInitializedTwice() public {
        vm.expectRevert();
        vault.initialize(outsider, outsider, token);
        assertEq(vault.treasury(), treasury);
        assertTrue(vault.hasRole(vault.DEFAULT_ADMIN_ROLE(), owner));
    }

    function test_WithdrawalsAreRoleGatedCappedAndRateLimited() public {
        vm.prank(outsider);
        vm.expectRevert();
        vault.withdrawToTreasury(SMALL_WITHDRAWAL);

        vm.prank(treasuryOps);
        vm.expectRevert(UpgradeableVault.WaitingPeriod.selector);
        vault.withdrawToTreasury(SMALL_WITHDRAWAL);

        vm.warp(block.timestamp + WAITING_PERIOD);
        vm.prank(treasuryOps);
        vm.expectRevert();
        vault.withdrawToTreasury(WITHDRAWAL_LIMIT + 1);

        vm.prank(treasuryOps);
        vault.withdrawToTreasury(WITHDRAWAL_LIMIT);
        assertEq(token.balanceOf(treasury), WITHDRAWAL_LIMIT);

        vm.prank(treasuryOps);
        vm.expectRevert(UpgradeableVault.WaitingPeriod.selector);
        vault.withdrawToTreasury(SMALL_WITHDRAWAL);

        vm.warp(block.timestamp + WAITING_PERIOD);
        vm.prank(treasuryOps);
        vault.withdrawToTreasury(SMALL_WITHDRAWAL);
        assertEq(token.balanceOf(treasury), WITHDRAWAL_LIMIT + SMALL_WITHDRAWAL);
    }

    function test_RescueCannotTouchTheVaultAsset() public {
        VaultAsset stray = new VaultAsset(1_000_000e18);
        stray.transfer(address(vault), 500e18);

        vm.prank(outsider);
        vm.expectRevert();
        vault.rescueERC20(stray, outsider, 1e18);

        // No role can sweep the vault's own asset: it only leaves through capped withdrawals.
        vm.prank(sweeper);
        vm.expectRevert(UpgradeableVault.CannotRescueAsset.selector);
        vault.rescueERC20(token, treasury, 1e18);

        vm.prank(sweeper);
        vault.rescueERC20(stray, treasury, 500e18);
        assertEq(stray.balanceOf(treasury), 500e18);
        assertEq(token.balanceOf(address(vault)), VAULT_BALANCE);
    }

    function test_PauseIsAdminOnlyAndBlocksWithdrawals() public {
        vm.prank(outsider);
        vm.expectRevert();
        vault.pause();

        vm.prank(owner);
        vault.pause();
        assertTrue(vault.paused());

        vm.warp(block.timestamp + WAITING_PERIOD);
        vm.prank(treasuryOps);
        vm.expectRevert();
        vault.withdrawToTreasury(0.1 ether);

        vm.prank(owner);
        vault.unpause();
        assertFalse(vault.paused());
    }

    function test_UpgradeNeedsAdminAndKeepsState() public {
        UpgradeableVault v2 = new UpgradeableVaultV2();

        vm.prank(outsider);
        vm.expectRevert();
        vault.upgradeToAndCall(address(v2), "");

        vm.prank(owner);
        vault.upgradeToAndCall(address(v2), "");

        UpgradeableVaultV2 upgraded = UpgradeableVaultV2(address(vault));
        assertEq(upgraded.version(), 2);
        assertEq(address(upgraded.token()), address(token));
        assertEq(upgraded.treasury(), treasury);
        assertEq(token.balanceOf(address(vault)), VAULT_BALANCE);
    }

    // ------------------------------------------------------------------ wallet registry

    function _create(address beneficiary, uint256 salt) internal {
        walletRegistry.createWallet(beneficiary, salt);
    }

    function test_WalletIsCreatedForTheBeneficiaryWithALockedDownSetup() public {
        vm.prank(outsider);
        _create(alice, 0);

        address wallet = walletRegistry.wallets(alice);
        assertTrue(wallet != address(0));
        assertEq(token.balanceOf(wallet), PAYMENT, "reward paid to the wallet");
        assertFalse(walletRegistry.beneficiaries(alice), "beneficiary consumed");
        assertEq(Safe(payable(wallet)).getThreshold(), 1);
        address[] memory owners = Safe(payable(wallet)).getOwners();
        assertEq(owners.length, 1);
        assertEq(owners[0], alice);
        (address[] memory modules,) = Safe(payable(wallet)).getModulesPaginated(address(1), 1);
        assertEq(modules.length, 0);
    }

    function test_OnlyRegisteredBeneficiariesAndOnlyOnce() public {
        vm.prank(outsider);
        vm.expectRevert();
        _create(outsider, 0);

        vm.prank(outsider);
        _create(bob, 3);

        vm.prank(outsider);
        vm.expectRevert();
        _create(bob, 4);

        assertEq(token.balanceOf(address(walletRegistry)), REWARD_POOL - PAYMENT);
    }

    function test_DirectFactoryCallsUsingTheRegistryAsCallbackAreRejected() public {
        // Attempt 1: sneak a module in through the setup data.
        address[] memory owners = new address[](1);
        owners[0] = alice;
        bytes memory malicious = abi.encodeCall(
            Safe.setup,
            (owners, 1, outsider, hex"00", address(0), address(0), 0, payable(address(0)))
        );
        vm.prank(outsider);
        vm.expectRevert(); // the factory bubbles the callback revert without data
        walletFactory.createProxyWithCallback(singleton, malicious, 0, walletRegistry);

        // Attempt 2: even a perfectly benign setup is rejected when it did not come from the registry.
        bytes memory benign = abi.encodeCall(
            Safe.setup,
            (owners, 1, address(0), "", address(0), address(0), 0, payable(address(0)))
        );
        vm.prank(outsider);
        vm.expectRevert(); // the factory bubbles the callback revert without data
        walletFactory.createProxyWithCallback(singleton, benign, 1, walletRegistry);

        assertEq(token.balanceOf(address(walletRegistry)), REWARD_POOL);
        assertTrue(walletRegistry.beneficiaries(alice));
    }

    function test_RegistryManagementIsOwnerOnly() public {
        address newcomer = makeAddr("newcomer");

        vm.prank(outsider);
        vm.expectRevert();
        walletRegistry.addBeneficiary(newcomer);

        vm.startPrank(owner);
        walletRegistry.addBeneficiary(newcomer);
        assertTrue(walletRegistry.beneficiaries(newcomer));
        walletRegistry.removeBeneficiary(newcomer);
        assertFalse(walletRegistry.beneficiaries(newcomer));

        walletRegistry.setPaused(true);
        vm.expectRevert();
        _create(alice, 0);
        walletRegistry.setPaused(false);
        vm.stopPrank();

        _create(alice, 0);
        assertEq(token.balanceOf(walletRegistry.wallets(alice)), PAYMENT);
    }

    function test_OwnershipTransferIsTwoStep() public {
        address successor = makeAddr("successor");

        vm.prank(owner);
        walletRegistry.transferOwnership(successor);
        assertEq(walletRegistry.owner(), owner);

        vm.prank(successor);
        walletRegistry.acceptOwnership();
        assertEq(walletRegistry.owner(), successor);

        vm.prank(owner);
        vm.expectRevert();
        walletRegistry.addBeneficiary(outsider);
    }

    function test_RewardsRequireTheRegistryToBeFunded() public {
        vm.startPrank(owner);
        address[] memory beneficiaries = new address[](1);
        beneficiaries[0] = outsider;
        WalletRegistry emptyRegistry = new WalletRegistry(singleton, address(walletFactory), address(token), beneficiaries);
        vm.stopPrank();

        vm.prank(alice);
        vm.expectRevert(WalletRegistry.NotEnoughFunds.selector);
        emptyRegistry.createWallet(outsider, 0);

        assertTrue(emptyRegistry.beneficiaries(outsider), "beneficiary not consumed on failure");
    }
}
