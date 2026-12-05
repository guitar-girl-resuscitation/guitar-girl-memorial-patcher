//! Derive a single-ABI container from our verified, signed universal output.
//! APK bytes, certificates, package identity and version never change.
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{self, Read, Write},
    path::Path,
};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

pub fn single_abi(source: &Path, output: &Path, abi: &str) -> io::Result<()> {
    let (keep, omit) = match abi {
        "arm64-v8a" => ("config.arm64_v8a", "config.armeabi_v7a"),
        "armeabi-v7a" => ("config.armeabi_v7a", "config.arm64_v8a"),
        _ => return Err(io::Error::other("unsupported output ABI")),
    };
    let mut archive = ZipArchive::new(File::open(source)?)?;
    let mut doc: Value =
        serde_json::from_reader(archive.by_name("manifest.json")?.take(1024 * 1024))?;
    let rows = doc["split_apks"]
        .as_array_mut()
        .ok_or_else(|| io::Error::other("missing splits"))?;
    let expected = ["base", "base_assets", keep, omit];
    if rows.len() != 4
        || expected
            .iter()
            .any(|id| !rows.iter().any(|r| r["id"] == *id))
    {
        return Err(io::Error::other("expected signed dual-ABI output"));
    }
    rows.retain(|r| r["id"] != omit);
    let mut files = Vec::new();
    let mut total = 0u64;
    for row in rows {
        let name = row["file"]
            .as_str()
            .ok_or_else(|| io::Error::other("missing split name"))?;
        if !name.ends_with(".apk")
            || name.contains(['/', '\\'])
            || files.contains(&name.to_owned())
            || (row["id"] != "base" && row["id"] != name.trim_end_matches(".apk"))
        {
            return Err(io::Error::other("invalid split name"));
        }
        total = total
            .checked_add(archive.by_name(name)?.size())
            .ok_or_else(|| io::Error::other("size overflow"))?;
        files.push(name.to_owned());
    }
    doc["split_configs"] = json!([keep, "base_assets"]);
    doc["total_size"] = json!(total);
    if archive.index_for_name("icon.png").is_some() {
        files.push("icon.png".into());
    }
    let mut tmp = tempfile::NamedTempFile::new_in(output.parent().unwrap_or(Path::new(".")))?;
    let mut out = ZipWriter::new(tmp.as_file_mut());
    // Rebuilding after a crash between publishing the checksum and the file
    // must reproduce exactly the same outer container.
    let opts = SimpleFileOptions::default()
        .last_modified_time(zip::DateTime::default())
        .compression_method(CompressionMethod::Stored);
    out.start_file("manifest.json", opts)?;
    out.write_all(&serde_json::to_vec_pretty(&doc)?)?;
    for name in files {
        out.start_file(&name, opts)?;
        io::copy(&mut archive.by_name(&name)?, &mut out)?;
    }
    out.finish()?.sync_all()?;
    tmp.persist_noclobber(output)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_both_lists_and_preserves_signed_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("all.xapk");
        let mut z = ZipWriter::new(File::create(&src).unwrap());
        let opts = SimpleFileOptions::default();
        let ids = [
            "base",
            "base_assets",
            "config.arm64_v8a",
            "config.armeabi_v7a",
        ];
        let mut rows = vec![];
        for id in ids {
            let file = format!("{id}.apk");
            z.start_file(&file, opts).unwrap();
            z.write_all(id.as_bytes()).unwrap();
            rows.push(json!({"id":id,"file":file}));
        }
        z.start_file("manifest.json", opts).unwrap();
        z.write_all(
            json!({"split_apks":rows,"version_code":"800053"})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
        z.finish().unwrap();
        for (abi, keep) in [("arm64-v8a", ids[2]), ("armeabi-v7a", ids[3])] {
            let dst = dir.path().join(abi);
            single_abi(&src, &dst, abi).unwrap();
            let mut z = ZipArchive::new(File::open(&dst).unwrap()).unwrap();
            assert_eq!(z.len(), 4);
            let doc: Value = serde_json::from_reader(z.by_name("manifest.json").unwrap()).unwrap();
            assert_eq!(doc["version_code"], "800053");
            assert_eq!(doc["split_configs"], json!([keep, "base_assets"]));
            assert_eq!(doc["split_apks"].as_array().unwrap().len(), 3);
            let mut size = 0;
            for id in ["base", "base_assets", keep] {
                let mut bytes = vec![];
                z.by_name(&format!("{id}.apk"))
                    .unwrap()
                    .read_to_end(&mut bytes)
                    .unwrap();
                assert_eq!(bytes, id.as_bytes());
                size += bytes.len();
            }
            assert_eq!(doc["total_size"], size);
            assert!(single_abi(&dst, &dir.path().join("bad"), abi).is_err());
        }
    }
}
