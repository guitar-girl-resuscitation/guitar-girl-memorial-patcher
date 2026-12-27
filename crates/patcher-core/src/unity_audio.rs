//! Unity 6000.2.10f1 (UUM-121082). Its AAudio driver requires two session
//! functions first exported at API 28. Let API 27 use Unity's existing
//! OpenSL ES / AudioTrack choice, including the matching route-change check.
//! Only Apktool's disposable copy is edited, before alignment and signing.
use super::{File, Path, PipelineError, Seek, SeekFrom, Write, sha256_file};
use crate::manifest::AndroidAbi;

pub(super) fn split_abi(name: &str) -> Option<AndroidAbi> {
    [AndroidAbi::Arm64, AndroidAbi::ArmV7]
        .into_iter()
        .find(|abi| abi.split_name() == name)
}

struct AudioPatch<'a> {
    source: &'a str,
    result: &'a str,
    // File offsets of the immediate byte in the two SDK comparisons.
    // The conditions remain SDK <= threshold and SDK > threshold.
    offsets: [u64; 2],
    immediate: u8,
}

fn profile(abi: AndroidAbi) -> AudioPatch<'static> {
    match abi {
        AndroidAbi::Arm64 => AudioPatch {
            source: "F3C198F8047ADCE3EE390E0DEB7B44ABA341B0A8906E4A8D783DA1FC184C6D30",
            result: "D21D2865D4EE880D6DDC729568D7B399D1512F5145164D7820799E5E97A6A6FE",
            offsets: [0xa6f219, 0xa6f07d],
            immediate: 27 << 2, // AArch64 CMP W0, #imm12 (bits 10..21).
        },
        AndroidAbi::ArmV7 => AudioPatch {
            source: "2C646793E1FF972D904BF7020B6104913C4849F47033F2579C5BFF5B394348B7",
            result: "559C98B6DC8853972FF7A7478594D98A4ED91303837C3B01C9BE34153BFB5C3D",
            offsets: [0x5e3884, 0x5e3776],
            immediate: 27, // Thumb CMP R0, #imm8.
        },
    }
}

pub(super) fn patch(path: &Path, abi: AndroidAbi) -> Result<(), PipelineError> {
    apply(path, abi, profile(abi))
}

fn apply(path: &Path, abi: AndroidAbi, spec: AudioPatch<'_>) -> Result<(), PipelineError> {
    if sha256_file(path)? != spec.source {
        return Err(PipelineError::PayloadMismatch(format!(
            "unsupported libunity.so for {abi:?} audio compatibility"
        )));
    }
    let mut file = File::options().write(true).open(path)?;
    for offset in spec.offsets {
        file.seek(SeekFrom::Start(offset))?;
        file.write_all(&[spec.immediate])?;
    }
    drop(file);
    if sha256_file(path)? != spec.result {
        return Err(PipelineError::PayloadMismatch(format!(
            "unexpected libunity.so after {abi:?} audio compatibility"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_splits_change_only_api_27_routing() {
        assert_eq!(split_abi("base_assets.apk"), None);
        assert_eq!(split_abi("config.x86.apk"), None);
        for (name, abi, shift) in [
            ("config.arm64_v8a.apk", AndroidAbi::Arm64, 2),
            ("config.armeabi_v7a.apk", AndroidAbi::ArmV7, 0),
        ] {
            assert_eq!(split_abi(name), Some(abi));
            let spec = profile(abi);
            assert_ne!(spec.offsets[0], spec.offsets[1]);
            let threshold = spec.immediate >> shift;
            for sdk in 24..=37 {
                assert_eq!(sdk > threshold, sdk > 26 && sdk != 27);
            }
        }
    }

    #[test]
    fn changes_both_thresholds_and_checks_the_result() {
        use sha2::{Digest, Sha256};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("player");
        for (abi, shift) in [(AndroidAbi::Arm64, 2), (AndroidAbi::ArmV7, 0)] {
            let before = [0xaa, 26 << shift, 0xbb, 26 << shift, 0xcc];
            let after = [0xaa, 27 << shift, 0xbb, 27 << shift, 0xcc];
            let original = hex::encode_upper(Sha256::digest(before));
            let expected = hex::encode_upper(Sha256::digest(after));
            for result in [&expected, &original] {
                std::fs::write(&path, before).unwrap();
                let spec = AudioPatch {
                    source: &original,
                    result,
                    offsets: [3, 1],
                    immediate: profile(abi).immediate,
                };
                assert_eq!(apply(&path, abi, spec).is_ok(), result == &expected);
                assert_eq!(std::fs::read(&path).unwrap(), after);
            }
        }
    }

    #[test]
    fn unknown_player_is_rejected_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("player");
        std::fs::write(&path, b"unknown").unwrap();
        for abi in [AndroidAbi::Arm64, AndroidAbi::ArmV7] {
            assert!(matches!(
                patch(&path, abi),
                Err(PipelineError::PayloadMismatch(_))
            ));
            assert_eq!(std::fs::read(&path).unwrap(), b"unknown");
        }
    }
}
