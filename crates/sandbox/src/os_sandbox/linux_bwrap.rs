    use super::*;
    use std::sync::OnceLock;
    use super::policy::is_glob_pattern;

    static BWRAP_PROBE: OnceLock<Option<PathBuf>> = OnceLock::new();

    fn find_bwrap() -> Option<PathBuf> {
        let path_var = std::env::var_os("PATH")?;
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join("bwrap");
            if cand.is_file() {
                return Some(cand);
            }
        }
        None
    }

    pub fn probe_bwrap() -> Option<&'static PathBuf> {
        BWRAP_PROBE
            .get_or_init(|| {
                let bwrap = find_bwrap()?;
                let mut cmd = std::process::Command::new(&bwrap);
                for sys in ["/usr", "/bin", "/sbin", "/lib", "/lib64", "/etc"] {
                    if Path::new(sys).exists() {
                        cmd.args(["--ro-bind", sys, sys]);
                    }
                }
                cmd.args([
                    "--dev",
                    "/dev",
                    "--proc",
                    "/proc",
                    "--unshare-net",
                    "--die-with-parent",
                    "--",
                    "/bin/true",
                ]);
                let out = cmd.output().ok()?;
                out.status.success().then_some(bwrap)
            })
            .as_ref()
    }

    pub fn collect_denied_files(
        roots: &[PathBuf],
        denied_paths: &[PathBuf],
    ) -> Vec<PathBuf> {
        if denied_paths.is_empty() {
            return Vec::new();
        }
        let mut gsb = GlobSetBuilder::new();
        let mut exact_paths = Vec::new();
        for d in denied_paths {
            let raw = d.to_string_lossy();
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.starts_with("~/") || Path::new(trimmed).is_absolute() {
                if Path::new(trimmed).is_absolute() && !is_glob_pattern(trimmed) {
                    exact_paths.push(PathBuf::from(trimmed));
                }
                continue;
            }
            if let Ok(g) = Glob::new(trimmed) {
                gsb.add(g);
            }
            if !trimmed.contains('/')
                && let Ok(g) = Glob::new(&format!("**/{trimmed}"))
            {
                gsb.add(g);
            }
        }
        let Ok(globset) = gsb.build() else {
            return Vec::new();
        };
        let mut hits = BTreeSet::new();
        for root in roots {
            for exact in &exact_paths {
                if exact.starts_with(root) && exact.is_file() {
                    hits.insert(exact.clone());
                }
            }
            scan_dir_for_denied(root, root, &globset, &mut hits, 0);
        }
        hits.into_iter().collect()
    }

    fn scan_dir_for_denied(
        base: &Path,
        dir: &Path,
        globset: &GlobSet,
        hits: &mut BTreeSet<PathBuf>,
        depth: usize,
    ) {
        if depth > 6 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            if name == ".git" || name == "target" || name == "node_modules" {
                continue;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                scan_dir_for_denied(base, &path, globset, hits, depth + 1);
            } else if ft.is_file() {
                let rel = path.strip_prefix(base).unwrap_or(&path);
                if globset.is_match(rel)
                    || path.file_name().is_some_and(|f| globset.is_match(f))
                {
                    hits.insert(path);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    /// Builds a bubblewrap argv.
    ///
    /// * `permissive = false` (`strict_untrusted`): the historical whitelist shape — only
    ///   the granted read/write roots exist inside the namespace, everything else is
    ///   invisible.
    /// * `permissive = true` (legacy ws shape): Codex-style shape — the whole host root
    ///   is bound **read-only** (reads are unrestricted), the granted write roots are
    ///   re-bound read-write on top, and credential files are shadowed with `/dev/null`
    ///   so shell pipelines (`base64 .env`) cannot leak them into transcripts.
    pub fn wrap_with_bwrap(
        program: &str,
        args: &[String],
        cwd: &Path,
        read_roots: &[PathBuf],
        write_roots: &[PathBuf],
        denied_files: &[PathBuf],
        offline: bool,
        permissive: bool,
    ) -> Option<(String, Vec<String>)> {
        let bwrap = probe_bwrap()?;
        if !permissive && denied_files.is_empty() {
            return None;
        }
        let mut bwrap_args: Vec<String> = Vec::new();
        bwrap_args.push("--die-with-parent".to_owned());
        if offline {
            bwrap_args.push("--unshare-net".to_owned());
        }
        if permissive {
            // Whole host read-only; later binds override earlier ones.
            bwrap_args.extend(["--ro-bind".to_owned(), "/".to_owned(), "/".to_owned()]);
        } else {
            for sys in ["/usr", "/bin", "/sbin", "/lib", "/lib64", "/etc"] {
                if Path::new(sys).exists() {
                    bwrap_args.extend(["--ro-bind".to_owned(), sys.to_owned(), sys.to_owned()]);
                }
            }
            for r in read_roots {
                let s = r.to_string_lossy();
                let covered_by_sys = ["/usr", "/bin", "/sbin", "/lib", "/lib64", "/etc"]
                    .iter()
                    .any(|sys| s == *sys || s.starts_with(&format!("{sys}/")));
                if r.exists() && !covered_by_sys && !write_roots.iter().any(|w| w == r) {
                    let owned = s.into_owned();
                    bwrap_args.extend(["--ro-bind".to_owned(), owned.clone(), owned]);
                }
            }
        }
        bwrap_args.extend(["--dev".to_owned(), "/dev".to_owned(), "--proc".to_owned(), "/proc".to_owned()]);
        for w in write_roots {
            if w.exists() {
                let s = w.to_string_lossy().into_owned();
                bwrap_args.extend(["--bind".to_owned(), s.clone(), s]);
            }
        }
        for f in denied_files {
            if f.exists() {
                let s = f.to_string_lossy().into_owned();
                bwrap_args.extend(["--ro-bind".to_owned(), "/dev/null".to_owned(), s]);
            }
        }
        bwrap_args.extend([
            "--chdir".to_owned(),
            cwd.to_string_lossy().into_owned(),
            "--".to_owned(),
            program.to_owned(),
        ]);
        bwrap_args.extend(args.iter().cloned());
        Some((bwrap.to_string_lossy().into_owned(), bwrap_args))
    }

    /// Builds the `guard` (denylist-only) bubblewrap argv: the whole host is bound
    /// **read-write** (default allow — no toolchain allowlist to miss), each deny-write
    /// blacklist entry is re-bound **read-only** on top (later binds override earlier
    /// ones, mirroring a Seatbelt `(deny file-write* …)` rule), and detected workspace
    /// credential files are shadowed with `/dev/null` so pipelines cannot leak them.
    /// All other reads stay open, so `git push/fetch`, `ssh`, `scp` and any compiler or
    /// package manager run untouched. Entries are canonicalized first so symlinks
    /// (macOS `/private`, or `/bin` → `/usr/bin`) resolve to their real spellings.
    pub fn wrap_guard_denywrite(
        program: &str,
        args: &[String],
        cwd: &Path,
        denied_paths: &[PathBuf],
        shadowed_files: &[PathBuf],
        offline: bool,
    ) -> Option<(String, Vec<String>)> {
        let bwrap = probe_bwrap()?;
        let mut bwrap_args: Vec<String> = Vec::new();
        bwrap_args.push("--die-with-parent".to_owned());
        if offline {
            bwrap_args.push("--unshare-net".to_owned());
        }
        bwrap_args.extend(["--bind".to_owned(), "/".to_owned(), "/".to_owned()]);
        bwrap_args.extend([
            "--dev".to_owned(),
            "/dev".to_owned(),
            "--proc".to_owned(),
            "/proc".to_owned(),
        ]);
        let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
        for d in denied_paths {
            let trimmed = d.to_string_lossy().trim().to_owned();
            if trimmed.is_empty() || trimmed.starts_with('~') {
                continue;
            }
            let Ok(canon) = std::fs::canonicalize(&trimmed) else {
                continue;
            };
            if !seen.insert(canon.clone()) {
                continue;
            }
            let s = canon.to_string_lossy().into_owned();
            bwrap_args.extend(["--ro-bind".to_owned(), s.clone(), s]);
        }
        // Workspace credential files: the read shadow keeps `base64 .env`-style exfil
        // out of transcripts without touching anything outside the workspace scan.
        for f in shadowed_files {
            if f.is_file() && seen.insert(f.clone()) {
                let s = f.to_string_lossy().into_owned();
                bwrap_args.extend(["--ro-bind".to_owned(), "/dev/null".to_owned(), s]);
            }
        }
        bwrap_args.extend([
            "--chdir".to_owned(),
            cwd.to_string_lossy().into_owned(),
            "--".to_owned(),
            program.to_owned(),
        ]);
        bwrap_args.extend(args.iter().cloned());
        Some((bwrap.to_string_lossy().into_owned(), bwrap_args))
    }
