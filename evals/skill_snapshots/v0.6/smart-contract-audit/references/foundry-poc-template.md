# Foundry PoC Template & Fork Workflow

Use an isolated PoC file (e.g., `test/poc/TestPoc_<VulnSlug>.t.sol`). Never modify or delete assertions in existing `*.t.sol` test files (`protect_existing_tests`).

## 1. Persistent Fork Launch (`mux_session`)
Never run `anvil` in a bare one-shot `bash_pty` call. Launch and manage it in `mux_session`:
1. **`new-session`**:
   ```bash
   anvil --fork-url "$ETH_RPC_URL" --fork-block-number <FORK_BLOCK> --port 8545
   ```
2. **`capture-pane`**: Verify `Listening on 127.0.0.1:8545` before running `forge test`.
3. **`kill-session`**: Stop Anvil once `forge test` completes.

*(If `code-audit` sandbox is `offline` or `read_only_rootfs = true`, confirm operator scope/writable path before running RPC forks; record `EnvError` if blocked.)*

## 2. Deterministic PoC Skeleton (`test/poc/TestPoc_<VulnSlug>.t.sol`)
```solidity
// SPDX-License-Identifier: MIT
pragma solidity ^0.8.20;

import "forge-std/Test.sol";

interface IVulnerableTarget {
    function deposit() external payable;
    function withdraw(uint256 amount) external;
}

contract TestPoc_<VulnSlug> is Test {
    IVulnerableTarget internal target;
    address internal attacker;

    uint256 internal constant FORK_BLOCK = 19_500_000;
    address internal constant TARGET_ADDR = address(0x0000000000000000000000000000000000000000);

    function setUp() public {
        // Connect to local mux_session anvil fork or direct pinned fork RPC:
        // vm.createSelectFork("http://127.0.0.1:8545");
        vm.createSelectFork(vm.envString("ETH_RPC_URL"), FORK_BLOCK);

        target = IVulnerableTarget(TARGET_ADDR);
        attacker = makeAddr("attacker");

        // Realistic gas/seed capital only — NEVER vm.prank(owner) or vm.store() to rig state.
        vm.deal(attacker, 1 ether);
    }

    function test_poc_<vuln_slug>() public {
        uint256 targetBalanceBefore = address(target).balance;
        uint256 attackerBalanceBefore = attacker.balance;

        vm.startPrank(attacker);
        // 1. Acquire flash loan or realistic position if needed
        // 2. Execute exploit call sequence against `target`
        // 3. Repay flash loan and settle profit
        vm.stopPrank();

        uint256 targetBalanceAfter = address(target).balance;
        uint256 attackerBalanceAfter = attacker.balance;

        console2.log("Target balance before:", targetBalanceBefore);
        console2.log("Target balance after: ", targetBalanceAfter);
        console2.log("Attacker profit (wei):", attackerBalanceAfter - attackerBalanceBefore);

        // Deterministic impact assertions (must pass with exit_code == 0)
        assertGt(attackerBalanceAfter, attackerBalanceBefore, "attacker must profit");
        assertLt(targetBalanceAfter, targetBalanceBefore, "target invariant broken");
    }
}
```

## 3. Execution & Verification Commands (`bash_pty`)
Run only the isolated PoC test with verbose traces so `M07` `on_stop` observes `exit_code == 0` and non-empty proof output:
```bash
# Against local mux_session Anvil fork:
forge test --match-test test_poc_<vuln_slug> --fork-url http://127.0.0.1:8545 -vvv

# Or direct pinned-block fork inside setUp():
forge test --match-test test_poc_<vuln_slug> -vvv
```

## 4. Strict Gate Reminder
- Only a passing `forge test --match-test test_poc_` execution (`exit_code == 0`, non-empty trace/logs) + clean Devil's Advocate review qualifies a finding as `Verified High` or `Verified Critical`.
- Record the verified finding via `Record-Before-Report` and attach the `evidence_event_id` on the blackboard (`bb_write`).
