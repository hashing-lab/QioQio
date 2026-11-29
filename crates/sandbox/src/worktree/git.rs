use super::*;

pub(crate) async fn run_git(dir: &Path, args: &[&str]) -> CoreResult<(i32, Vec<u8>, String)> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .await
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                CoreError::NotFound("git executable not found in PATH".to_owned())
            } else {
                CoreError::Io(err)
            }
        })?;
    let code = output.status.code().unwrap_or(-1);
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    Ok((code, output.stdout, stderr))
}

pub(crate) async fn run_git_ok(dir: &Path, args: &[&str]) -> CoreResult<Vec<u8>> {
    let (code, stdout, stderr) = run_git(dir, args).await?;
    if code != 0 {
        return Err(CoreError::Sandbox(format!(
            "git {} failed (exit={code}): {stderr}",
            args.join(" ")
        )));
    }
    Ok(stdout)
}

pub(crate) async fn git_rev_parse_stdout(dir: &Path, args: &[&str]) -> CoreResult<String> {
    let bytes = run_git_ok(dir, args).await?;
    Ok(String::from_utf8_lossy(&bytes).trim().to_owned())
}

pub(crate) fn ensure_exclude_entry(git_common_dir: &Path, entry: &str) -> CoreResult<()> {
    let info_dir = git_common_dir.join("info");
    std::fs::create_dir_all(&info_dir)?;
    let exclude_path = info_dir.join("exclude");
    let existing = match std::fs::read_to_string(&exclude_path) {
        Ok(s) => s,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(CoreError::Io(err)),
    };
    if existing.lines().any(|line| line.trim() == entry) {
        return Ok(());
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(entry);
    updated.push('\n');
    std::fs::write(&exclude_path, updated)?;
    Ok(())
}

pub(crate) fn parse_nul_paths(bytes: &[u8]) -> BTreeSet<PathBuf> {
    bytes
        .split(|&b| b == 0)
        .filter(|slice| !slice.is_empty())
        .map(|slice| PathBuf::from(String::from_utf8_lossy(slice).into_owned()))
        .collect()
}

pub(crate) async fn has_git_identity(dir: &Path) -> bool {
    let name_ok = run_git(dir, &["config", "--get", "user.name"])
        .await
        .is_ok_and(|(c, out, _)| c == 0 && !String::from_utf8_lossy(&out).trim().is_empty());
    let email_ok = run_git(dir, &["config", "--get", "user.email"])
        .await
        .is_ok_and(|(c, out, _)| c == 0 && !String::from_utf8_lossy(&out).trim().is_empty());
    name_ok && email_ok
}

pub(crate) async fn detect_conflicts_unlocked(
    repo_root: &Path,
    source_branch: &str,
    target_branch: &str,
) -> CoreResult<ConflictReport> {
    let (target_code, _, target_err) =
        run_git(repo_root, &["rev-parse", "--verify", target_branch]).await?;
    if target_code != 0 {
        return Err(CoreError::NotFound(format!(
            "target branch '{target_branch}' not found: {target_err}"
        )));
    }

    let (src_code, _, src_err) =
        run_git(repo_root, &["rev-parse", "--verify", source_branch]).await?;
    if src_code != 0 {
        return Err(CoreError::NotFound(format!(
            "source branch '{source_branch}' not found: {src_err}"
        )));
    }

    let (base_code, base_out, base_err) =
        run_git(repo_root, &["merge-base", target_branch, source_branch]).await?;
    if base_code != 0 {
        return Err(CoreError::Conflict(format!(
            "no common merge-base between '{target_branch}' and '{source_branch}': {base_err}"
        )));
    }
    let merge_base = String::from_utf8_lossy(&base_out).trim().to_owned();

    let source_range = format!("{merge_base}..{source_branch}");
    let target_range = format!("{merge_base}..{target_branch}");

    let src_bytes = run_git_ok(
        repo_root,
        &["-c", "core.quotepath=false", "diff", "-z", "--name-only", &source_range],
    )
    .await?;
    let tgt_bytes = run_git_ok(
        repo_root,
        &["-c", "core.quotepath=false", "diff", "-z", "--name-only", &target_range],
    )
    .await?;

    let src_files = parse_nul_paths(&src_bytes);
    let tgt_files = parse_nul_paths(&tgt_bytes);
    let conflicting_files: Vec<PathBuf> = src_files.intersection(&tgt_files).cloned().collect();
    let has_conflicts = !conflicting_files.is_empty();
    let details = has_conflicts.then(|| {
        let joined: Vec<String> = conflicting_files
            .iter()
            .map(|p| p.display().to_string())
            .collect();
        format!(
            "both '{source_branch}' and '{target_branch}' modified: {}",
            joined.join(", ")
        )
    });

    Ok(ConflictReport {
        source_branch: source_branch.to_owned(),
        target_branch: target_branch.to_owned(),
        conflicting_files,
        has_conflicts,
        details,
    })
}
