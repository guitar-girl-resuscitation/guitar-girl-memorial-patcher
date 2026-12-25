//! A deployment can serve a previously signed set. Only a fully verified
//! build publishes a receipt. Never relabel a new build as an older release.
use super::*;
use ggfm_patcher_core::AndroidVersion;
use std::io;

#[derive(Serialize, Deserialize, PartialEq, Debug)]
struct Receipt {
    fingerprint: String,
    apk: u32,
}

impl AppState {
    pub(super) fn generation(&self) -> AndroidVersion {
        let v = &self.config.versions;
        AndroidVersion::deployment(v.revision, v.deployment_revision).expect("validated at startup")
    }

    pub(super) fn apk_version(&self) -> AndroidVersion {
        self.retained.clone().unwrap_or_else(|| self.generation())
    }

    pub(super) fn apk_root(&self) -> PathBuf {
        // Legacy supervisors prune top-level APKs by *worker* revision.
        self.config.cache_root.join("apk-cache")
    }

    fn receipt(&self) -> Receipt {
        Receipt {
            fingerprint: self.deployment_fingerprint.clone(),
            apk: self.apk_version().revision,
        }
    }

    pub(super) fn apk_key(&self) -> String {
        self.receipt().key()
    }

    pub(super) fn complete_set(&self, path: &Path) -> bool {
        let ready = |p: &Path| p.is_file() && p.with_extension("sha256").is_file();
        let complete = |path: &Path| ready(path)
            && (self.config.artifacts.additional_native.is_none()
                || ["armeabi-v7a", "arm64-v8a"]
                    .iter()
                    .all(|abi| ready(&variant_path(path, abi))));
        complete(path) && (self.config.discord.is_none() || complete(&discord_path(path)))
    }
}

impl Receipt {
    fn key(&self) -> String {
        hex::encode_upper(Sha256::digest(format!(
            "apk-v2/{}/{}",
            self.fingerprint, self.apk
        )))
    }
}

fn receipts(root: &Path) -> io::Result<BTreeMap<u32, PathBuf>> {
    let mut sorted = BTreeMap::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "release") || !entry.file_type()?.is_file() {
            continue;
        }
        if let Some(n) = path
            .file_stem()
            .and_then(|s| s.to_str()?.parse::<u32>().ok())
        {
            sorted.insert(n, path);
        }
    }
    Ok(sorted)
}

pub(super) fn select(state: &AppState) -> io::Result<Option<AndroidVersion>> {
    let root = state.apk_root();
    fs::create_dir_all(&root)?;
    let current = state.generation().revision;
    // Use only the immediate predecessor (or this generation on restart).
    // Searching for any matching fingerprint could downgrade A -> B -> A.
    let all = receipts(&root)?;
    let Some((&generation, path)) = all.range(..=current).next_back() else {
        return Ok(None);
    };
    let record: Receipt = serde_json::from_slice(&fs::read(path)?)?;
    if record.apk > generation || record.apk == 0 {
        return Err(io::Error::other("invalid APK receipt"));
    }
    if record.fingerprint != state.deployment_fingerprint {
        if generation == current {
            return Err(io::Error::other(
                "APK inputs changed without a new deployment revision",
            ));
        }
        return Ok(None);
    }
    if !state.complete_set(&root.join(format!("{}.apk", record.key()))) {
        if generation == current && record.apk != current {
            return Err(io::Error::other(
                "retained APK missing; use a new deployment revision",
            ));
        }
        return Ok(None);
    }
    AndroidVersion::retained(record.apk)
        .map(Some)
        .map_err(io::Error::other)
}

pub(super) fn publish(state: &AppState) -> io::Result<()> {
    let root = state.apk_root();
    let generation = state.generation().revision;
    let path = root.join(format!("{generation}.release"));
    let record = state.receipt();
    if path.exists() {
        if serde_json::from_slice::<Receipt>(&fs::read(path)?)? != record {
            return Err(io::Error::other("conflicting APK receipt"));
        }
        return Ok(());
    }
    let mut tmp = tempfile::NamedTempFile::new_in(&root)?;
    serde_json::to_writer(&mut tmp, &record)?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(path).map_err(|e| e.error)?;
    if let Err(e) = retire(&root) {
        tracing::warn!(error=%e, "deferred old APK cache cleanup");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_protects_live_workers_and_shared_sets() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mut apks = Vec::new();
        for n in [1, 2, 3, 4, 5] {
            let r = Receipt {
                fingerprint: format!("build{n}"),
                apk: n,
            };
            let apk = root.join(format!("{}.apk", r.key()));
            fs::write(&apk, b"signed").unwrap();
            fs::write(apk.with_extension("sha256"), "A".repeat(64)).unwrap();
            fs::write(apk.with_extension("lease"), b"").unwrap();
            let path = root.join(format!("{n}.release"));
            fs::write(&path, serde_json::to_vec(&r).unwrap()).unwrap();
            if n != 3 {
                fs::File::options()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_modified(SystemTime::now() - Duration::from_secs(9 * 86400))
                    .unwrap();
            }
            if n == 5 {
                fs::copy(path, root.join("6.release")).unwrap();
            }
            apks.push(apk);
        }
        let live = fs::File::open(apks[0].with_extension("lease")).unwrap();
        live.lock_shared().unwrap();
        retire(root).unwrap();
        assert!(apks[0].exists() && !apks[1].exists());
        assert!(apks[2..].iter().all(|p| p.exists()));
        // A concurrently spawned process can briefly inherit the open file
        // description on Unix. End the simulated lease before checking cleanup.
        live.unlock().unwrap();
        drop(live);
        retire(root).unwrap();
        assert!(!apks[0].exists());
        assert!(apks[2..].iter().all(|p| p.exists()));
    }
}

// Multiple worker generations may serve the same bytes during a handover.
pub(super) fn lease(state: &AppState) -> io::Result<fs::File> {
    let file = fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(state.apk_root().join(format!("{}.lease", state.apk_key())))?;
    file.lock_shared()?;
    Ok(file)
}

// Run under the build lock. Retain the two latest distinct APK sets, at least
// a week of history, and any set still held by a live worker. Never derive a
// filesystem path directly from the contents of a receipt.
fn retire(root: &Path) -> io::Result<()> {
    let mut seen = std::collections::BTreeSet::new();
    let mut keep = std::collections::BTreeSet::new();
    let mut expired = Vec::new();
    for (_, path) in receipts(root)?.into_iter().rev() {
        let r: Receipt = serde_json::from_slice(&fs::read(&path)?)?;
        let key = r.key();
        let newest = seen.insert(key.clone());
        if path.metadata()?.modified()?.elapsed().unwrap_or_default()
            < Duration::from_secs(7 * 86400)
            || (newest && seen.len() <= 2)
        {
            keep.insert(key);
        } else {
            expired.push((key, path));
        }
    }
    for (key, receipt) in expired {
        if !keep.contains(&key) {
            let marker = root.join(format!("{key}.lease"));
            let Ok(lock) = fs::File::options().read(true).write(true).open(&marker) else {
                continue;
            };
            if lock.try_lock().is_err() {
                continue;
            }
            let base = root.join(format!("{key}.apk"));
            let rpc = discord_path(&base);
            for apk in [
                variant_path(&rpc, "arm64-v8a"),
                variant_path(&rpc, "armeabi-v7a"),
                rpc,
                variant_path(&base, "arm64-v8a"),
                variant_path(&base, "armeabi-v7a"),
                base,
            ] {
                let side = apk.with_extension("sha256");
                if !apk.is_file() || !side.is_file() || apk.is_symlink() || side.is_symlink() {
                    continue;
                }
                let digest = fs::read_to_string(&side)?;
                let digest = digest.trim().to_ascii_uppercase();
                if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
                    continue;
                }
                fs::remove_file(apk)?;
                fs::remove_file(side)?;
                let edge = root.join(format!("{digest}.edge-key"));
                if edge.is_file() && !edge.is_symlink() {
                    fs::remove_file(edge)?;
                }
            }
            drop(lock);
            fs::remove_file(marker)?;
            keep.insert(key);
        }
        fs::remove_file(receipt)?;
    }
    Ok(())
}
