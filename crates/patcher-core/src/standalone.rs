use super::*;

fn invalid(message: &str) -> PipelineError {
    PipelineError::OutputValidation(message.into())
}

fn signature(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    name == "stamp-cert-sha256"
        || upper.starts_with("META-INF/")
            && (upper == "META-INF/MANIFEST.MF"
                || [".SF", ".RSA", ".DSA", ".EC"]
                    .iter()
                    .any(|ext| upper.ends_with(ext)))
}

// Preserve compressed assets as-is. Never merge resources.arsc or executable
// code from a feature split into the base by guessing resource or DEX IDs.
pub(super) fn merge(
    files: &BTreeMap<String, PathBuf>,
    base: &str,
    dest: &Path,
    only: Option<&str>,
) -> Result<(), PipelineError> {
    let mut names = BTreeSet::new();
    let mut writer = ZipWriter::new(File::create_new(dest)?);
    for (split, path) in files {
        let mut zip = ZipArchive::new(File::open(path)?)?;
        for i in 0..zip.len() {
            let entry = zip.by_index(i)?;
            let name = entry.name();
            if entry.is_dir() || signature(name) || (split != base && name == "AndroidManifest.xml")
            {
                continue;
            }
            if split != base {
                let expected = match split.as_str() {
                    "base_assets.apk" => "assets/",
                    "config.arm64_v8a.apk" => "lib/arm64-v8a/",
                    "config.armeabi_v7a.apk" => "lib/armeabi-v7a/",
                    _ => return Err(invalid("unexpected split")),
                };
                if !name.starts_with(expected) {
                    return Err(PipelineError::OutputValidation(format!(
                        "unexpected payload {name} in {split}"
                    )));
                }
            }
            if name.starts_with("lib/") {
                if only.is_some_and(|abi| name.split('/').nth(1) != Some(abi)) {
                    continue;
                }
                if entry.compression() != CompressionMethod::Stored {
                    return Err(invalid("compressed native library"));
                }
            }
            if entry.enclosed_name().is_none() || !names.insert(name.to_owned()) {
                return Err(invalid("unsafe or duplicate standalone entry"));
            }
            writer.raw_copy_file(entry)?;
        }
    }
    writer.finish()?.sync_all()?;
    Ok(())
}

pub(super) fn check(path: &Path, abis: &[&str]) -> Result<(), PipelineError> {
    let mut apk = ZipArchive::new(File::open(path)?)?;
    for i in 0..apk.len() {
        let file = apk.by_index(i)?;
        if file.name().starts_with("lib/")
            && (!abis.contains(&file.name().split('/').nth(1).unwrap_or(""))
                || file.compression() != CompressionMethod::Stored
                || file.data_start() % 16384 != 0)
        {
            return Err(invalid("unexpected ABI or misaligned native library"));
        }
    }
    for abi in abis {
        for lib in [
            "libil2cpp.so",
            "libunity.so",
            "libggfm_bootstrap.so",
            "libggfm_server.so",
            "libdobby.so",
        ] {
            apk.by_name(&format!("lib/{abi}/{lib}"))?;
        }
    }
    validate_zip_entries(
        path,
        &[
            "classes.dex",
            "classes5.dex",
            "assets/ggfm/master.sqlite",
            "assets/AssetBundles/Android/table/table_db.ab",
            "assets/ggfm/update-source.json",
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn archive(dir: &Path, name: &str, entries: &[&str]) -> PathBuf {
        let path = dir.join(name);
        let mut writer = ZipWriter::new(File::create_new(&path).unwrap());
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for entry in entries {
            writer.start_file(*entry, opts).unwrap();
            writer.write_all(entry.as_bytes()).unwrap();
        }
        writer.finish().unwrap();
        path
    }

    #[test]
    fn fuse_and_filter_before_resigning() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let base = archive(
            root,
            "base.apk",
            &[
                "AndroidManifest.xml",
                "classes.dex",
                "META-INF/OLD.RSA",
                "META-INF/OLD.SF",
                "stamp-cert-sha256",
                "META-INF/services/custom",
            ],
        );
        let assets = archive(root, "assets.apk", &["AndroidManifest.xml", "assets/table"]);
        let v7 = archive(root, "v7.apk", &["lib/armeabi-v7a/game.so"]);
        let v8 = archive(root, "v8.apk", &["lib/arm64-v8a/game.so"]);
        let files = BTreeMap::from([
            ("base".into(), base),
            ("base_assets.apk".into(), assets),
            ("config.arm64_v8a.apk".into(), v8),
            ("config.armeabi_v7a.apk".into(), v7),
        ]);
        let full = root.join("universal.apk");
        merge(&files, "base", &full, None).unwrap();
        let zip = ZipArchive::new(File::open(&full).unwrap()).unwrap();
        assert_eq!(zip.len(), 6);
        for abi in ["arm64-v8a", "armeabi-v7a"] {
            let output = root.join(abi);
            merge(
                &BTreeMap::from([("base".into(), full.clone())]),
                "base",
                &output,
                Some(abi),
            )
            .unwrap();
            let mut zip = ZipArchive::new(File::open(output).unwrap()).unwrap();
            assert_eq!(zip.len(), 5);
            for name in [
                "AndroidManifest.xml",
                "classes.dex",
                "META-INF/services/custom",
                "assets/table",
                &format!("lib/{abi}/game.so"),
            ] {
                let mut text = String::new();
                zip.by_name(name)
                    .unwrap()
                    .read_to_string(&mut text)
                    .unwrap();
                assert_eq!(text, name);
            }
        }
    }

    #[test]
    fn rejects_collisions_and_unexpected_feature_code() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let base = archive(root, "base.apk", &["assets/a"]);
        for name in ["assets/a", "classes.dex", "resources.arsc", "../untrusted"] {
            let dir = tempfile::tempdir_in(root).unwrap();
            let assets = archive(dir.path(), "assets.apk", &[name]);
            let files = BTreeMap::from([
                ("base".into(), base.clone()),
                ("base_assets.apk".into(), assets),
            ]);
            assert!(merge(&files, "base", &dir.path().join("out.apk"), None).is_err());
        }
    }
}
