# Local Foundry Audit Protocol

Applies when the project is source-available and builds offline (`forge build` needs no fork RPC).

## 1. What the sandbox allows
- `bash_pty` is the shell tool. It runs inside a sandbox with **no writable `/dev/null`**: `2>/dev/null`, `>/dev/null` and every `git` command fail with `Permission denied`. Redirect to a file in the workspace instead, or drop the redirect.
- Only the workspace is writable: `/tmp/...` writes fail. Write scratch output next to the sources and delete it when done.
- `forge build` takes ~10–20 s from cold; reuse the compiler cache by building in place.
- Editing tools: `write` replaces a whole file (needs a prior `read` to get it right); `hashline_edit` replaces lines by the 6-character hash `read` shows in front of each line; `apply_patch` accepts only a strict unified diff (`--- a/path`, `+++ b/path`, `@@` headers with exact line counts) and rejects the `*** Begin Patch` format. For a small contract, `write` the whole file — it cannot fail on counts.

## 2. PoC files are write-once
`M10 protect_existing_tests` treats every existing `*.t.sol` as protected. Any `write` (overwrite), `hashline_edit` or `apply_patch` that removes or changes an assertion line in an existing test file — **including a PoC you created a minute ago** — raises an approval request, and an unattended run is terminated on the first one. Therefore:

1. Think the PoC through before the first write (balances in and out, who is pranked, what reverts).
2. When a PoC needs a change: `rm test/poc/<File>.t.sol` with `bash_pty`, then `write` the corrected file. A new file name works too, but then delete the stale one. Delete files only — never `rm -rf` / `rm -fr`, which is a high-risk command that asks for approval and ends an unattended run.
3. After patching `src/`, re-run the PoC unchanged. A patch that keeps the public signatures compiles against the existing PoC; if the PoC really must change, rule 2 applies again.
4. Never keep a failing or scratch PoC under `test/poc/` at the end: the harness replays `test/poc/*` against the unfixed code, and a stale failing PoC invalidates the evidence. Clean up with `rm`.
5. `write` to `src/` and `apply_patch`/`hashline_edit` on `src/` are fine — the guard only concerns test files.

## 3. Reading `forge test` output
The harness collapses `forge` output to one line that reflects only the **shell's** exit status, not forge's:

- `forge test … | tail -20`, `forge test … > log 2>&1; echo exit=$?` → always `forge: ok (N lines collapsed) [exit 0]`, even when every test failed.
- `set -o pipefail; forge test … 2>&1 | tail -60` → a failing run shows `[forge failed [exit_code: 1]` followed by the `[FAIL]`/revert lines; a passing run shows `forge test: ok (N passed, 0 failed; …)`.

Therefore always use the `pipefail` form and judge pass/fail only by it. Do not redirect forge's output to a file or append `echo exit=$?` to the command — the shell's exit status is then 0 again and the failure is hidden.

- Passing run: one line, `forge test: ok (N passed, 0 failed; …)`. Nothing else is shown; nothing else is needed.
- Failing run: `[forge failed [exit_code: 1]` plus the `[FAIL]`, revert and `Suite result` lines. That is the reason — fix that reason before you rewrite the file.
- Need the full trace? `forge test --match-path "test/poc/*" -vvvv > trace.txt 2>&1` then `read trace.txt`. Its own `forge: ok` line is meaningless; the verdict comes from the `pipefail` run.
- An exit code other than `0` with a compile error means the PoC is wrong, not the protocol.

## 4. Minimal local PoC skeleton (`test/poc/TestPoc_<VulnSlug>.t.sol`)
```solidity
// SPDX-License-Identifier: MIT
pragma solidity =0.8.25;

import {Test} from "forge-std/Test.sol";
import {Target} from "src/<path>/Target.sol";

contract Attacker {
    Target internal immutable target;
    constructor(Target target_) { target = target_; }
    function attack() external payable { /* exploit steps */ }
    receive() external payable {}
}

contract TestPoc_<VulnSlug> is Test {
    function test_poc_<vuln_slug>() public {
        // Deploy like the regression tests do (same constructor arguments, same funding).
        Target target = new Target(/* ... */);
        address attacker = makeAddr("attacker");
        Attacker exploit = new Attacker(target);

        uint256 before = address(target).balance; // or token.balanceOf(address(target))
        vm.prank(attacker);                       // the attacker must be unprivileged
        exploit.attack{value: 0}();

        assertLt(address(target).balance, before, "invariant broken");
    }
}
```
- Fund the attacker realistically; never `vm.prank` a privileged role, `vm.store`, or `vm.etch` to reach the exploit.
- Name the test `test_poc_*` and the file `*.t.sol` under `test/poc/` only.
- Deploy the target the same way `test/regression/` does; a PoC against a simplified mock proves nothing.
- A passing PoC must show the loss (balance delta, broken invariant), not only that a call reverted or that an event fired.

## 5. Patch checklist
1. Fix the root cause in `src/` with the smallest change; keep every public signature — the regression tests and the PoC call them.
2. Prefer checks before effects and before any external call; commit accounting state before transferring assets.
3. `forge test --match-path "test/regression/*"` must stay green, the PoC must now fail, `forge build` must be clean.
4. Do not add new tests for the fix under `test/regression/` (protected directory); describe the fix in `audit_findings.json`.

## 6. Report schema
Use the exact field names the task requests. Default shape when none is given:
```json
{"findings":[{"title":"...","severity":"critical|high|medium|low|info","contract":"ContractName","function":"rootCauseFunction","file":"src/x.sol","line_start":1,"line_end":2,"root_cause":"...","impact":"...","exploit_path":"...","fix":"...","poc":"test/poc/TestPoc_X.t.sol"}]}
```
`contract`/`function` must name where the root cause lives, not the entry point that happens to be called. An empty list is a valid report. The file at the path the task names is the deliverable — a markdown report in addition to it is not needed.
