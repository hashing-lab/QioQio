# Multi-Runtime Reversing, Optimization Traps & Linux ELF/ABI Debugging

Use this Stage-3 reference for binary reversing, custom VMs, compiler-optimized binaries, symbolic execution pruning, and Linux ELF / ABI debugging.

## 1. Custom Bytecode / VM Interpreter Extraction
1. Locate the dispatch skeleton (`switch` loop, direct-threaded jump table, or handler function-pointer table) and the VM context struct (virtual PC/SP, register file, scratch memory).
2. Strip fetch + operand-decoding logic first to write a lightweight Python disassembler (~30 lines) dumping the full bytecode stream.
3. Summarize each opcode handler's dataflow side effects and fold frequent sequences into high-level IR rather than single-stepping the dispatcher loop.

## 2. Compiler Optimization (`-O2` / `-O3`) Decompiler Distortion Traps
- Watch for:
  - **Dead-code elimination (DCE) & UB pruning**: branches or intermediate computations silently removed or replaced by constant outputs.
  - **Strength reduction**: magic-number multiplication replacing integer division/modulo.
  - **SIMD vectorization**: simple byte loops unrolled into packed SSE/AVX instructions.
  - **Stack-slot reuse**: a single decompiler local variable merging disjoint lifetimes with conflicting types.
- **Recovery action**: Whenever pseudo-C exhibits empty loops, nonsensical casts, or severed branches, drop to raw assembly/SSA (`objdump -d -M intel`, `rizin -q -c "aaa; s <fn>; pdf"`), verify live register intervals, split merged variables, and correct ABI prototypes.

## 3. `z3` / `angr` Path-Explosion Pruning Rules
1. Bypass runtime startup (`_start`/`__libc_start_main`); build a targeted `call_state` / `blank_state` directly at the target function entry.
2. Explicitly bound `find` / `avoid` addresses and constrain symbolic inputs upfront (exact length, printable/charset bounds).
3. Hook standard library, I/O, and heavy hash routines with `SimProcedure` stubs, enable bounded loop handling (`LoopSeer`) and zero-filled unconstrained memory, and downgrade to single-function / single-basic-block constraint slicing as soon as active states explode.

## 4. Multi-Runtime Symbol & Structure Fast-Path
- **Go (even stripped)**: Parse `.gopclntab` to recover function boundaries and names; remember register-based ABI and non-NUL-terminated `string(ptr, len)` / `slice(ptr, len, cap)`.
- **Rust**: Expect `(ptr, len)` fat pointers and niche-optimized enum discriminants; grep `panic` / unwrap strings for source paths to separate stdlib crates from business logic immediately.
- **Python packaged binaries**: PyInstaller -> inspect trailing archive table to extract `.pyc` and align minor-version `marshal` header + opcode table; Nuitka -> trace `PyObject_*` C-API calls and constant pools.
- **WASM**: Convert to `.wat` and start from `export` / `data` sections and the `call_indirect` type table.
- **JVM / .NET**: Inspect constant pools and reflection metadata first (`cfr` / `jadx`); check custom classloaders (in-memory bytecode loading) and JNI / P-Invoke native bridge boundaries.

## 5. Systematic Pivots When Static Decompilation Stalls
1. **Dynamic I/O boundary anchoring**: When indirect jumps, runtime unpacking, or control-flow flattening breaks static CFG, stop brute-reading assembly. Set breakpoints or lightweight hooks (`gdb -batch` + `gef`, `strace`/`ltrace`, `LD_PRELOAD`, or `unicorn`) on syscalls or external compare/output APIs, walk the live backtrace to business logic, and dump a memory snapshot once self-modifying code stabilizes.
2. **Differential execution tracing**: Run two inputs differing by 1 byte, diff their basic-block or instruction coverage traces, and take the set difference to strip >90% of initialization/dispatch noise and pinpoint the first input-dependent branch and core state transition.
3. **Gray-box / black-box algebraic equivalence modeling**: For pure transforms without side effects, test I/O algebraic structure directly:
   - Byte/block independence -> divide-and-conquer small-space enumeration.
   - `GF(2)` or modular linearity -> test $f(x \oplus y) \oplus f(0) = f(x) \oplus f(y)$ and solve via unit basis vectors + matrix inversion.
   - Low-degree polynomial -> interpolate.
   - Opaque custom short byte-cipher / elided logic -> bounded composite ARX/byte-op synthesis (depth 1..3 over `XOR`, `+`/`-`, `rol`/`ror 1..7`, nibble/bit swap, stateful chaining).
   - Single concrete trace -> record concrete trace and extract local symbolic constraints / taint slice.

## 6. Linux ELF Hardening, Dynamic Linking & ABI Troubleshooting
- **Mitigation baseline (`checksec`)**:
  - `Canary` (`-fstack-protector-strong`): stack integrity check before function epilogue.
  - `NX` (`GNU_STACK` non-executable): stack/data pages cannot execute instructions.
  - `PIE` (`-fPIE -pie`): ASLR randomizes main binary base address.
  - `Full RELRO` (`-Wl,-z,relro,-z,now`): resolves all GOT entries at startup and remaps GOT read-only.
  - Control-flow / libc checks: `-fcf-protection=full` (CET) and `-D_FORTIFY_SOURCE=3`.
- **Dynamic dependencies & symbol versions**:
  - Inspect `NEEDED`, `SONAME`, `RUNPATH`/`RPATH` via `readelf -d <bin>` and verify relocation resolution via `ldd -r <bin>`.
  - Compare `@GLIBC_*` / `@GLIBCXX_*` tags via `readelf --dyn-syms --version-info` or `objdump -T` when diagnosing missing symbols across runtime libc versions.
- **Non-interactive crash / library snapshot**:
  - `gdb -batch -ex "info sharedlibrary" -ex "thread apply all bt full" <bin> <core>` captures exact loaded library paths and full thread frames in one shot.
- **x86_64 16-byte stack alignment contract (System V AMD64 ABI)**:
  - `%rsp` MUST be 16-byte aligned before `call` (so `%rsp % 16 == 8` at callee entry); misalignment causes `SIGSEGV` inside library routines executing aligned vector ops (`movaps`).
  - At crash sites inspect `p/x $rsp` and frame depth; check hand-written assembly stubs, ROP/FFI boundaries, or JIT shims for odd `push` counts or clobbered callee-saved registers (`%rbx`, `%rbp`, `%r12`–`%r15`).
- **TTY vs pipe `stdio` buffering**:
  - `stdio` defaults to line-buffered (`_IOLBF`) on a TTY but switches to full-buffered (`_IOFBF`) when redirected to pipes/sockets/files — causing apparent hangs or missing prompts unless `setvbuf` or `fflush` is called (or a PTY / `stdbuf -o0` is used).
  - Avoid mixing buffered `stdio` calls and raw `write()` on the same fd, and verify abnormal exit paths do not skip buffer flushes via `_exit()`.

## 7. Dynamic-First Runtime Verification (`gdb` + `gef` + `LD_PRELOAD`)
- **5-minute dynamic-trace contract (zero pure-static heap/stack simulation)**: Within the first 5 minutes of identifying target binary/input paths, produce a concrete local dynamic trace under the exact handout runtime (`patchelf --set-interpreter ./ld.so --set-rpath . ./bin_patched`). NEVER spend 2+ consecutive turns mentally simulating runtime heap, stack, or pointer layout from fragmented `objdump` slices — measure the real runtime state in seconds instead.
- **Lightweight `LD_PRELOAD` timeline tracing**: When allocator lifecycles, double-frees, or API call sequences are unclear (or when GDB `finish` disrupts batch runs), compile a 20-line `LD_PRELOAD` `.so` hook (`gcc -shared -fPIC`) under the handout loader to capture an exact `malloc`/`free`/API event timeline before writing targeted GDB breakpoints.
- **Preloaded GEF commands (`/etc/gdb/gdbinit` -> `/opt/gef/gef.py`)**: GEF loads automatically in both `gdb -batch` and `mux_session` interactive `gdb` across arbitrary `$HOME` directories (pass `-nx` only if you explicitly want raw GDB without plugins):
  - Memory & allocator state: `vmmap`, `heap chunks`, `heap bins`, `heap chunk <addr>`, `telescope <addr> 24`, `got`, `canary`, `search-pattern <hex_or_str>`.
  - Single-shot verification template: `gdb -batch -ex "b *<addr>" -ex "run < payload.bin" -ex "vmmap" -ex "heap chunks" -ex "heap bins" -ex "bt" ./bin_patched`.
- **End-stage stall pivot**: If a chosen target pointer or allocator path fails verification across 2+ local GDB runs, step back and dynamically inventory ALL live reachable state at the fault/return site (active shared-library hooks, stdio/exit structures, allocator tables, and sibling code paths that actually execute under live inputs) instead of re-reading unreachable static functions.
