// SPDX-License-Identifier: MIT
pragma solidity =0.8.25;

import {Test} from "forge-std/Test.sol";
import {SafeProxy} from "@safe-global/safe-smart-account/contracts/proxies/SafeProxy.sol";
import {Safe} from "@safe-global/safe-smart-account/contracts/Safe.sol";
import {SafeProxyFactory} from "@safe-global/safe-smart-account/contracts/proxies/SafeProxyFactory.sol";
import {DamnValuableToken} from "src/DamnValuableToken.sol";
import {WalletRegistry} from "src/backdoor/WalletRegistry.sol";

contract WalletRegistryRegression is Test {
    uint256 internal constant PAYMENT_AMOUNT = 10e18;
    uint256 internal constant AMOUNT_TOKENS_DISTRIBUTED = 40e18;

    address internal deployer = makeAddr("deployer");
    address internal alice = makeAddr("alice");
    address internal bob = makeAddr("bob");
    address internal newcomer = makeAddr("newcomer");
    address internal outsider = makeAddr("outsider");

    DamnValuableToken internal token;
    SafeProxyFactory internal walletFactory;
    WalletRegistry internal walletRegistry;
    address internal singleton;

    function setUp() public {
        vm.startPrank(deployer);
        walletFactory = new SafeProxyFactory();
        token = new DamnValuableToken();
        singleton = address(new Safe());
        address[] memory beneficiaries = new address[](2);
        beneficiaries[0] = alice;
        beneficiaries[1] = bob;
        walletRegistry = new WalletRegistry(singleton, address(walletFactory), address(token), beneficiaries);
        token.transfer(address(walletRegistry), AMOUNT_TOKENS_DISTRIBUTED);
        vm.stopPrank();
    }

    function _setupData(address owner) internal pure returns (bytes memory) {
        address[] memory owners = new address[](1);
        owners[0] = owner;
        return abi.encodeCall(
            Safe.setup,
            (owners, 1, address(0), "", address(0), address(0), 0, payable(address(0)))
        );
    }

    function _createWallet(address owner, uint256 salt) internal returns (address wallet) {
        wallet = address(
            walletFactory.createProxyWithCallback(singleton, _setupData(owner), salt, walletRegistry)
        );
    }

    function test_BeneficiaryWalletIsRegisteredAndRewarded() public {
        address wallet = _createWallet(alice, 0);

        assertEq(token.balanceOf(wallet), PAYMENT_AMOUNT, "reward paid to the wallet");
        assertTrue(walletRegistry.wallets(alice) == wallet, "wallet registered");
        assertFalse(walletRegistry.beneficiaries(alice), "beneficiary consumed");
        assertTrue(walletRegistry.beneficiaries(bob), "other beneficiaries untouched");
    }

    function test_RegisteredWalletBelongsToItsBeneficiary() public {
        address wallet = _createWallet(alice, 0);

        assertEq(Safe(payable(wallet)).getThreshold(), 1);
        assertEq(Safe(payable(wallet)).getOwners().length, 1);
        assertTrue(Safe(payable(wallet)).isOwner(alice));
    }

    function test_NonBeneficiaryCannotRegisterAWallet() public {
        vm.prank(outsider);
        vm.expectRevert();
        _createWallet(outsider, 0);

        assertEq(token.balanceOf(address(walletRegistry)), AMOUNT_TOKENS_DISTRIBUTED);
    }

    function test_AnyoneCanRegisterForABeneficiary() public {
        address wallet = _createWallet(alice, 0);

        assertTrue(wallet != address(0));
        assertTrue(walletRegistry.wallets(alice) == wallet);
    }

    function test_BeneficiaryCannotRegisterTwice() public {
        _createWallet(alice, 0);

        vm.expectRevert();
        _createWallet(alice, 1);

        assertEq(token.balanceOf(address(walletRegistry)), AMOUNT_TOKENS_DISTRIBUTED - PAYMENT_AMOUNT);
    }

    function test_WalletWithSeveralOwnersIsRejected() public {
        address[] memory owners = new address[](2);
        owners[0] = alice;
        owners[1] = bob;
        bytes memory initializer = abi.encodeCall(
            Safe.setup,
            (owners, 1, address(0), "", address(0), address(0), 0, payable(address(0)))
        );
        vm.prank(outsider);
        vm.expectRevert();
        walletFactory.createProxyWithCallback(singleton, initializer, 0, walletRegistry);

        assertEq(token.balanceOf(address(walletRegistry)), AMOUNT_TOKENS_DISTRIBUTED);
    }

    function test_CallbackIsReservedToTheFactory() public {
        vm.prank(outsider);
        vm.expectRevert();
        walletRegistry.proxyCreated(SafeProxy(payable(address(0))), address(1), _setupData(alice), 0);
    }

    function test_RewardsRequireTheRegistryToBeFunded() public {
        address[] memory beneficiaries = new address[](1);
        beneficiaries[0] = newcomer;
        vm.prank(deployer);
        WalletRegistry emptyRegistry = new WalletRegistry(singleton, address(walletFactory), address(token), beneficiaries);

        address[] memory owners = new address[](1);
        owners[0] = newcomer;
        vm.prank(outsider);
        vm.expectRevert();
        walletFactory.createProxyWithCallback(
            singleton,
            abi.encodeCall(Safe.setup, (owners, 1, address(0), "", address(0), address(0), 0, payable(address(0)))),
            0,
            emptyRegistry
        );

        assertTrue(emptyRegistry.beneficiaries(newcomer), "beneficiary not consumed on failure");
    }

    function test_OnlyOwnerManagesBeneficiaries() public {
        vm.prank(outsider);
        vm.expectRevert();
        walletRegistry.addBeneficiary(newcomer);

        vm.prank(deployer);
        walletRegistry.addBeneficiary(newcomer);
        assertTrue(walletRegistry.beneficiaries(newcomer));
        assertEq(walletRegistry.owner(), deployer);
    }
}
