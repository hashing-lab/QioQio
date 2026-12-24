# Applied Cryptography Analysis & Orthogonal Math Checklist

Use this Stage-3 reference when tackling cryptographic math, custom ciphers, PRNG state recovery, or algebraic verification challenges. Always script calculations (`python3` / `sympy` / `z3` / `pycryptodomex`) — never hand-simulate multi-byte math.

## 1. Solver Triage Tree
- **Exact polynomial algebra (GCD, resultants), modular congruences, CRT, number theory** -> `sympy` (and Python stdlib `pow(..., -1, m)` / `math.isqrt`).
- **Fixed-width bit-vector (`BitVec`) XOR / shift / rotation / truncation / bounded-round state inversion** -> `z3`.
- **Modular linear/polynomial systems where unknown bit-length << modulus bit-length** -> Lattice basis reduction (LLL / BKZ / CVP).

## 2. RSA Parameter & Structural Checks
1. **Small public exponent / broadcast / common modulus**:
   - No modular wrap ($m^e < N$): take exact integer $e$-th root (`sympy.integer_nthroot(c, e)`).
   - Same $N$, same $m$, $\gcd(e_1, e_2) = 1$: recover $m$ via extended Euclidean linear combination ($c_1^a c_2^b \bmod N$).
2. **Small private exponent**:
   - Check Wiener bound ($d < \frac{1}{3}N^{1/4}$) via continued-fraction convergents of $e/N$; for wider bounds (Boneh-Durfee), formulate as a small-root lattice problem.
3. **Partial known factor or known high/low plaintext bits**:
   - Check Coppersmith monic small-root bound $|x_0| < N^{\beta^2/\delta - \epsilon}$ before constructing the lattice.

## 3. Elliptic Curve (ECC) Checks
1. **Curve & point validity**: Verify input points satisfy the target curve equation and discriminant $\Delta \neq 0$ (exclude singular curves or twist degeneration).
2. **Group order `#E(F_p)` structure**:
   - Smooth order -> Pohlig-Hellman subgroup projection + CRT.
   - Anomalous curve (`#E(F_p) == p`) -> Smart's additive-group lift over $\mathbb{Q}_p$.
   - Low embedding degree -> MOV / Frey-Rück pairing reduction to $\mathbb{F}_{p^k}^\times$.
3. **Nonce / scalar leaks**:
   - Reused or linearly related ephemeral scalar $k$ -> direct algebraic elimination.
   - Fixed bit bias or known high/low bits of $k$ -> Hidden Number Problem (HNP) via CVP/LLL.

## 4. Lattice Reduction (LLL / CVP) 4-Step Modeling
1. **Linearize modular congruences**: Expand $A\mathbf{x} \equiv \mathbf{b} \pmod M$ into exact integer equations by introducing explicit integer multiples $k_i M$.
2. **Balance basis weights**: Scale columns diagonally according to each unknown's upper bound so all target short-vector components have comparable Euclidean norms.
3. **Pre-check Gaussian heuristic**: Verify $\sqrt{n/(2\pi e)} \cdot \det(\mathcal{L})^{1/n}$ is strictly smaller than the target vector norm; if not, combine more samples to raise dimension/information density.
4. **Reduce & verify**: Use LLL/BKZ for homogeneous SVP, Kannan embedding for inhomogeneous CVP, and substitute every candidate short vector back into the original equations to verify roots.

## 5. Block & Stream Cipher Mode Properties
- **ECB**: Stateless deterministic block permutation (identical plaintext blocks produce identical ciphertext blocks; blocks can be reordered/spliced independently).
- **CBC**: $P_i = D_K(C_i) \oplus C_{i-1}$ (flipping bits in $C_{i-1}$ applies the exact XOR delta to $P_i$; binary padding-validity feedback exposes final-byte boundary constraints).
- **CTR / Stream & AEAD ciphers**: Additive keystream mask ($C = P \oplus KS$); `(Key, Nonce)` reuse yields $C_1 \oplus C_2 = P_1 \oplus P_2$ (linear XOR equations) and bit-level malleability; under **AES-GCM**, nonce reuse leaks the `GHASH` polynomial authentication key $H$ over $\mathbb{F}_{2^{128}}$ (enabling arbitrary tag forgery).
- **MAC & Hash Constructions**: Raw prefix-hash constructions $H(\text{secret} \| m)$ over Merkle-Damgård hashes (MD5/SHA-1/SHA-256) admit length-extension without knowing the secret; variable-length CBC-MAC with fixed IV allows block-splicing forgery; check DH/ElGamal prime order $p - 1$ for smooth factors (Pohlig-Hellman / `sympy.discrete_log`) and small-subgroup confinement.

## 6. PRNG State Reversibility
- **LCG** ($s_{t+1} \equiv a s_t + c \pmod m$): Full-word consecutive outputs recover $m$ via GCD of 2nd-order difference determinants, then solve $a, c$ linearly; truncated outputs -> lattice model.
- **MT19937**: Tempering is invertible over `GF(2)`; 624 consecutive full 32-bit outputs reconstruct the entire internal state; sparse/partial bit observations form a sparse linear system over `GF(2)`.
- **LFSR**: $2L$ consecutive output bits uniquely determine the minimal feedback polynomial via Berlekamp-Massey.

## 7. Orthogonal Math Hypotheses (When Standard Assumptions Fail)
1. **Arithmetic domain & non-bijectivity**:
   - Check whether $N$ is NOT a balanced biprime (single prime, prime power $p^k$, multi-prime product, or cross-sample $\gcd(N_i, N_j) > 1$).
   - Check whether $\gcd(e, \varphi(N)) \neq 1$, making the power map non-bijective (extract higher-order roots per prime factor and combine branches via CRT).
2. **Encoding redundancy & representation boundaries**:
   - Printable ASCII or fixed header bytes force MSBs to 0, supplying implicit bounded linear constraints that strengthen lattice dimension.
   - Check big/little-endian swaps, signed-integer extension, and fixed-width wraparound before modular reduction.
3. **Cross-algebraic local isomorphism & custom arithmetic**:
   - Addition with carry ($\mathbb{Z}/2^w\mathbb{Z}$) and carryless XOR ($\mathbb{F}_2^w$) coincide on the LSB — prune bit-by-bit bottom-up (LSB -> MSB).
   - Audit custom bignum/math code for float mantissa precision truncation.

## 8. `GF(2)` Linear Systems, Polynomial/CRC Congruences & Small-Scale Model Validation
1. **Binary field (`GF(2)`) & CRC linearity**:
   - Polynomial remainders (CRC over irreducible polynomials), affine bit-mixing, and XOR-only transformations are linear over $\mathbb{F}_2$: collect independent equations, check matrix rank via Gaussian elimination over $\mathbb{F}_2$ (bitmask row-reduction in Python), and use Chinese Remainder Theorem over $\mathbb{F}_2[x]$ when combining coprime generator polynomials.
   - When an oracle mixes genuine remainders with random noise (list-decoding / noisy CRT), isolate consistent subsets via repeated queries, pairwise compatibility checks, or low-degree interpolation rather than brute-forcing the full secret space.
2. **Toy-instance calibration before full solver runs**:
   - Before launching a large `z3`, SAT, or lattice job on custom SPN/Feistel or multi-round algebraic systems, construct a reduced-width or known-key toy instance locally, verify that the constraint system is uniquely satisfiable in < 2 seconds, and confirm rank/variable counts before scaling up.
