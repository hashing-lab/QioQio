# False-Positive Exclusions & Invariant Checks

Two gates: first stop reporting hardened code as vulnerable (§1), then audit the invariants that separate a real ledger bug from a benign flow (§2).

## 1. Hardened look-alikes — do not report as High/Critical
For each pattern confirm the *hardened* form is complete; only a missing piece is a finding.

| Pattern | Why it is safe when complete | Missing piece that makes it a bug |
|---|---|---|
| Admin function behind `onlyOwner`/`onlyRole`/timelock (`setFee`, `pause`, `rescueERC20`, `withdrawToTreasury`) | Unprivileged callers revert; privileged misuse is a trust assumption | The modifier is absent, bypassable, or granted to a public contract |
| `rescueERC20(token, to, amount)` | Only tokens sent by mistake can leave | The staking/underlying asset is rescuable (backing can be pulled) |
| ERC-4626 share maths with a virtual offset (`10 ** decimalsOffset`) | Donation / first-depositor inflation is bounded to dust | `convertToShares` uses raw `totalAssets()` with no offset |
| Claim/payout loops (Merkle, rewards) | The "claimed" bit and the counter are written **before** the transfer; re-entrancy guard | State committed after the transfer, or only when the loop moves to the next token |
| `unchecked { ... }` blocks | Safe when the bound is proven by a preceding `require`/arith context | No bound, or underflow reachable by an external caller |
| Flash loans with ERC-3156 callback to the borrower contract only | The lender never forwards caller-chosen calldata to a third party | `target`/`data` chosen by the caller, or balance checked before fees/repayment are accounted |

The regression tests are part of this check: when a test already demonstrates that an attack
path fails (a donation that does not dilute depositors, a sweep that reverts), the hardened form
is complete for that path.

## 2. Invariant audit procedure (state / ledger)
1. **Write the equations**: for each asset, `contract balance == Σ user liabilities (+ accrued fees / reserved rewards)`. For each claim right: `Σ payouts == Σ valid claims`. For each price/ratio: what the ratio is checked against.
2. **Walk every external function that changes one side** and ask which other side moves with it: a callback that credits an internal balance, a `deposit()` reachable while a loan is outstanding, a payout inside a loop whose bookkeeping happens later.
3. **For each accounting check** (solvency, share price, `claimed` totals): list the external paths by which an unprivileged account can move one side without the other — direct token transfers in or out, callbacks that re-enter the accounting functions, same-block changes — and read what the code does on each. A check that holds under all of them is not a finding; prove a divergence with a PoC before reporting one.
4. **For every decision that reads a live balance or price** (oracle reads, reward bases): can an unprivileged account move that value in the same transaction before the decision (callback, same-block deposit, direct transfer)?
5. **Time ordering**: state that is read after external calls can be manipulated by the callee; require checks → effects → interactions.
6. Prove each suspected divergence with a PoC before it becomes a finding; if the hardened form is complete, record nothing (or an `info` note).
