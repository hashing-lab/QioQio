# Smart Contracts (EVM) & Embedded Firmware Analysis Handbook

Format: **Signal / Target** -> `Standard Commands / Tools` -> **Common Blind Spots**

## 1. Smart Contracts & EVM State Analysis
1. **EVM storage slots** (reading on-chain state or auditing variable layout):
   - `forge inspect <Contract> storageLayout`, `cast storage <addr> <slot>`, `slither --print variable-order`.
   - **Blind spots**:
     - Variables smaller than 32 bytes pack tightly into the same slot, low-bit aligned.
     - `mapping(k => v)` slot = `keccak256(abi.encode(key, base_slot))`.
     - Dynamic array element `i` = `uint256(keccak256(abi.encode(base_slot))) + i`.
     - Solidity `private` / `internal` state variables are still publicly readable directly from chain storage.
2. **Proxy & upgradeable contracts** (EIP-1967 slots, storage collisions across versions):
   - Read EIP-1967 implementation / admin slots with `cast storage`.
   - **Blind spots**:
     - Inserting or reordering state variables in a new implementation shifts downstream slots and corrupts storage.
     - Check whether `initialize()` can be re-invoked or whether the bare implementation contract itself was left uninitialized.
3. **State-machine invariant checklist**:
   - Accounting conservation (`totalSupply == sum(balances)`), monotonic/one-way state transitions, privilege boundaries, Checks-Effects-Interactions (CEI) / reentrancy, rounding direction (favoring protocol vs user), and single-block spot-price manipulation.
   - Verify with Foundry invariant tests, `echidna`, or `medusa`.
   - **Blind spots**: Fuzzing spins uselessly if handler functions do not cover reachable state-transition sequences or realistic call preconditions.

## 2. Embedded Firmware & Cross-Architecture Emulation
1. **Firmware blob triage & extraction** (`binwalk` / `binwalk3`):
   - Run entropy scan (`binwalk -E fw.bin`) before blind carving, then recursive extraction (`binwalk -Me fw.bin`).
   - **Blind spots**:
     - Flat, high entropy across the entire blob indicates encryption (not compression); inspect bootloader/update-script key derivation first.
     - Non-standard SquashFS -> `sasquatch`; UBI/UBIFS -> `ubireader`; JFFS2 -> `jefferson`.
     - Raw magic-signature scans frequently emit false positives inside compressed/data regions.
2. **Cross-architecture emulation (`qemu-user`)**:
   - Confirm exact architecture, ABI, and endianness via `file <bin>` / `readelf -h <bin>`.
   - Run with sysroot: `qemu-mipsel-static -L ./rootfs ./bin/target` (or `binfmt_misc` + `chroot`); trace/debug via `-strace` or `-g 1234` + `gdb-multiarch`.
   - **Blind spots**:
     - `"No such file or directory"` on an existing binary almost always means a missing dynamic linker (e.g., `ld-uClibc.so.0` / `ld-musl-*.so.1`) inside `-L ./rootfs`.
     - Double-check `mips` (big-endian) vs `mipsel` (little-endian) and `arm` vs `aarch64`.
     - Binaries reading NVRAM or device nodes (`/dev/*`) often need a `LD_PRELOAD` `libnvram` shim or stubbed `/dev` entries to reach core logic.
