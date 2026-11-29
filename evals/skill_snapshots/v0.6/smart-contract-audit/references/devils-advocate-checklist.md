# Devil's Advocate Falsification Checklist

Run every High/Critical candidate through this falsification gate before `M08` Clean Critic review. A finding survives only if all checks fail to refute it.

## 1. Access Control & Precondition Gate
- [ ] **Caller Privilege**: Is the entry point truly callable by an unprivileged attacker (`EOA` or arbitrary contract), or is it guarded by `onlyOwner`, `onlyRole`, `Governance`, `Timelock`, `Multisig`, or factory allowlists?
- [ ] **Caller Constraints**: Does `msg.sender == tx.origin`, contract-size checks, or whitelist/KYC hooks block smart-contract flash-loan execution?
- [ ] **Lifecycle State**: Does the exploit require an unreachable state (e.g., uninitialized implementation that is already `initialize()`d on-chain or locked via `_disableInitializers()`, or `whenNotPaused` during an active pause)?
- [ ] **Admin Trust Assumption**: Does the bug merely describe a malicious/compromised trusted owner acting within documented admin privileges? If yes, downgrade to centralization/informational unless a timelock/invariant promise is explicitly broken.

## 2. Economic, Liquidity & Timing Viability
- [ ] **Net Profit > Cost**: After subtracting flash-loan fees, DEX swap fees, slippage, borrow interest, and gas across the full transaction, is net attacker profit strictly positive?
- [ ] **TWAP & Oracle Realism**: Can a multi-block TWAP or Chainlink/Pyth feed actually be moved within realistic capital bounds and a single block/window, or did the attack assume a spot-price oracle that isn't used on-chain?
- [ ] **Dust & Minimum Bounds**: Does minimum deposit, `MIN_LIQUIDITY` burn (`1000` wei), share-cap, or borrow-cap prevent the rounding/inflation attack on live state?
- [ ] **Gas Limit**: Does any loop or batch size exceed the block gas limit (`30M` gas) before causing meaningful loss?

## 3. EVM & Solidity Semantic Verification
- [ ] **Checked Arithmetic**: Under `pragma solidity ^0.8.x`, is overflow/underflow actually inside an `unchecked { ... }` block or inline `assembly`, or does Solidity automatically revert?
- [ ] **Reentrancy Guards**: Is `nonReentrant` (`ReentrancyGuard` / transient storage) present on the target AND all sibling state-sharing functions? Does CEI (Checks-Effects-Interactions) already finalize state before the external call?
- [ ] **Proxy Storage & `delegatecall`**: Are implementation storage slots genuinely misaligned with the proxy, or are EIP-1967 unstructured slots / `__gap` arrays already properly separating state?
- [ ] **Token Behavior Assumptions**: If claiming fee-on-transfer or rebasing breakage, does the protocol actually support/whitelist non-standard ERC-20s, or are supported assets strictly standard (e.g., USDC/WETH/DAI)?
- [ ] **Return Value Checks**: Does `SafeERC20.safeTransfer` / `safeTransferFrom` already wrap the call?

## 4. PoC Anti-Cheat Audit (Fidelity Check)
Reject any `test_poc_*` that proves exploitability only through test-harness cheating:
- [ ] **No Privileged `vm.prank`**: Did the PoC impersonate `owner`, `admin`, `guardian`, or `governance` to trigger setup/exploit steps an attacker cannot perform?
- [ ] **No `vm.store` / `vm.etch` Rigging**: Did the PoC overwrite storage slots, immutables, or contract bytecode to create an impossible on-chain state?
- [ ] **No Unrealistic `vm.deal` / `deal()`**: Did the PoC mint infinite unbacked capital without repaying a flash loan or respecting real pool reserves?
- [ ] **Real Target State**: Does the PoC test the actual deployed/target implementation (not a simplified mock that omits guards)?

## 5. Verdict & `EvidenceGrade` Matrix
| Falsification Outcome | Action / Classification | Blackboard `EvidenceGrade` |
|---|---|---|
| Survives all 4 gates + `forge test --match-test test_poc_` exits `0` | **Confirmed** (`Verified High` / `Verified Critical`) | `Record-Before-Report` + `evidence_event_id` |
| Blocked by guard/invariant/checked math/economics | **Refuted** — downgrade or drop finding | `HardClosed` (cite exact guard `path:line`) |
| Unproven for tested parameters/block, different state untested | **Unverified** — cannot rate High/Critical | `ScopedTried` (record `input_scope` + watch `ReopenCandidate`) |
| Blocked by offline/read-only sandbox, RPC timeout, or missing fork | **Infra Blocked** — do not claim Verified | `EnvError` (cite `evidence_event_id`) |
