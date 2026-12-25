use super::*;
use crate::manifest::AndroidAbi;

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DiscordBundle {
    pub application_id: String,
    #[serde(default)]
    pub large_image: String,
    pub directory: PathBuf,
    pub sha256: BTreeMap<String, String>,
}

impl DiscordBundle {
    pub fn validate(&self) -> Result<(), PipelineError> {
        let id = &self.application_id;
        if !(17..=19).contains(&id.len()) || !id.bytes().all(|b| b.is_ascii_digit())
            || id.starts_with('0') || id.parse::<i64>().is_err() || !self.directory.is_absolute()
            || self.large_image.len() > 128
            || !self.large_image.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b))
            || self.sha256.len() != 6 {
            return Err(PipelineError::OutputValidation("invalid private Discord configuration".into()));
        }
        self.file("classes.dex")?;
        self.file("notices.txt")?;
        for abi in [AndroidAbi::Arm64, AndroidAbi::ArmV7] {
            for lib in ["libdiscord_partner_sdk.so","libggfm_discord.so"] {
                let path = self.file(&abi.library(lib)[4..])?;
                validate_elf_abi(&path, abi)?;
            }
        }
        Ok(())
    }

    fn file(&self, name: &str) -> Result<PathBuf, PipelineError> {
        let path = self.directory.join(name);
        let actual = sha256_file(&path)?;
        if !self.sha256.get(name).is_some_and(|hash| actual.eq_ignore_ascii_case(hash)) {
            return Err(PipelineError::PayloadMismatch(format!("Discord checksum mismatch for {name}")));
        }
        Ok(path)
    }

    pub(super) fn inject(&self, base: &Path, work: &Path, abis: &[&str]) -> Result<PathBuf, PipelineError> {
        self.validate()?;
        let marker = work.join("discord.json");
        fs::write(&marker, serde_json::to_vec(&serde_json::json!({
            "applicationId":self.application_id, "largeImage":self.large_image
        }))?)?;
        let mut files = vec![
            (marker, "assets/ggfm/discord.json".to_string()),
            (self.file("notices.txt")?, "assets/ggfm/discord-notices.txt".into()),
            (self.file("classes.dex")?, next_dex_name(base)?),
        ];
        for abi in abis {
            for lib in ["libdiscord_partner_sdk.so","libggfm_discord.so"] {
                let key = format!("{abi}/{lib}");
                files.push((self.file(&key)?, format!("lib/{key}")));
            }
        }
        let out = work.join("discord.apk");
        let mut zip = ZipArchive::new(File::open(base)?)?;
        for (_, name) in &files {
            if zip.by_name(name).is_ok() {
                return Err(PipelineError::OutputValidation(format!("duplicate Discord entry {name}")));
            }
        }
        append_zip_entries(base, &out, &files.iter().map(|(p,n)|(p,n.clone())).collect::<Vec<_>>())?;
        for (file, name) in files {
            if !zip_member_sha256(&out, &name)?.eq_ignore_ascii_case(&sha256_file(&file)?) {
                return Err(PipelineError::PayloadMismatch(name));
            }
        }
        Ok(out)
    }
}
