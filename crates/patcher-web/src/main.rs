use std::{
    collections::BTreeMap,
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    Json, Router,
    body::Body,
    extract::{Path as AxumPath, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use futures_util::StreamExt;
use ggfm_patcher_core::{
    ArtifactVersions, BuildStage, ChallengeError, ChallengeState, ChunkChallenge, ChunkProof,
    CompatibilityManifest, Limits, PatchArtifacts, PatchPlan, Pipeline, SigningConfig, Toolchain,
    sha256_file, verify_xapk,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::{
    io::AsyncWriteExt,
    sync::{Mutex, Semaphore},
};
use tokio::io::AsyncReadExt;

mod security;
mod gateway;
mod edge;
mod activity;
mod releases;

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Config {
    listen: String,
    discord: Option<ggfm_patcher_core::DiscordBundle>,
    compatibility_manifest: PathBuf,
    cache_root: PathBuf,
    work_root: PathBuf,
    tools: ToolConfig,
    artifacts: ArtifactConfig,
    signing: SigningConfigFile,
    versions: VersionConfig,
    prebuilt: Option<PrebuiltConfig>,
    application_id: Option<String>,
    #[serde(default)]
    security: security::SecurityConfig,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolConfig {
    java: PathBuf,
    apktool_jar: PathBuf,
    python: PathBuf,
    aapt2: PathBuf,
    zipalign: PathBuf,
    apksigner: PathBuf,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ArtifactConfig {
    #[serde(default)]
    additional_native: Option<ggfm_patcher_core::NativeSupplement>,
    patch_root: PathBuf,
    bootstrap_dex: PathBuf,
    bootstrap_dex_sha256: String,
    bootstrap_so: PathBuf,
    bootstrap_so_sha256: String,
    dobby_so: PathBuf,
    dobby_sha256: String,
    server_so: PathBuf,
    server_sha256: String,
    policy_manifest: PathBuf,
    policy_sha256: String,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SigningConfigFile {
    keystore: PathBuf,
    alias: String,
    store_password_env: String,
    key_password_env: Option<String>,
    fingerprint: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct VersionConfig {
    patch_commit: String,
    patch_version: String,
    server_version: String,
    server_abi: u32,
    #[serde(default)]
    revision: u32,
    #[serde(default)]
    deployment_revision: Option<u32>,
    #[serde(default)]
    patch_updated_at: Option<String>,
    #[serde(default)]
    server_updated_at: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrebuiltConfig {
    operator_source_xapk: PathBuf,
}

struct PreparedSource {
    source: PathBuf,
    output: PathBuf,
    cache_key: String,
    source_len: u64,
    source_modified: SystemTime,
    output_len: u64,
    output_modified: SystemTime,
}

#[derive(Clone)]
struct DownloadGrant {
    path: PathBuf,
    expires_at: i64,
    transfer: bool,
    suffix: &'static str,
}

#[derive(Clone)]
struct AppState {
    config: Arc<Config>,
    compatibility: Arc<CompatibilityManifest>,
    worker: Arc<Semaphore>,
    challenges: Arc<Mutex<BTreeMap<String, ChallengeState>>>,
    downloads: Arc<Mutex<BTreeMap<String, DownloadGrant>>>,
    prebuilt: Option<Arc<PreparedSource>>,
    deployment_fingerprint: String,
    retained: Option<ggfm_patcher_core::AndroidVersion>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Health {
    ok: bool,
    heavy_worker_limit: usize,
    prebuilt_enabled: bool,
    source_version: String,
    source_sha256: String,
    android_version: ggfm_patcher_core::AndroidVersion,
    apk_revision: u32,
    components: serde_json::Value,
    android_abis: serde_json::Value,
    discord_available: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PatchReady {
    transfer_supported: bool,
    cache_key: String,
    download_token: String,
    expires_at: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChallengeRequest {
    source_sha256: String,
}

#[derive(Deserialize)]
struct ProofRequest {
    proof: ChunkProof,
}

#[derive(Debug)]
struct WebError(StatusCode, String);

impl IntoResponse for WebError {
    fn into_response(self) -> Response {
        if self.0.is_server_error() {
            tracing::error!(status = self.0.as_u16(), diagnostic = %self.1, "request failed internally");
            return (
                self.0,
                Json(serde_json::json!({"error": "service unavailable; retry later"})),
            )
                .into_response();
        }
        (self.0, Json(serde_json::json!({"error": self.1}))).into_response()
    }
}

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args().nth(1).as_deref() == Some("--network-capabilities") {
        println!("{{\"lanProxy\":true,\"universalArm\":true,\"blueGreen\":true,\"discordPresence\":true,\"apiVersion\":1}}");
        return Ok(());
    }
    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    if std::env::args().nth(1).as_deref() == Some("--gateway") {
        return gateway::serve().await;
    }
    let config_path = std::env::var_os("GGFM_PATCHER_CONFIG")
        .ok_or("GGFM_PATCHER_CONFIG must name the deployment configuration")?;
    let mut config: Config = serde_json::from_slice(&fs::read(config_path)?)?;
    let base = ggfm_patcher_core::AndroidVersion::resolve(config.versions.revision)?;
    config.versions.revision = base.revision;
    let version = ggfm_patcher_core::AndroidVersion::deployment(
        base.revision,
        config.versions.deployment_revision,
    )?;
    tracing::info!(version_code = version.version_code, version_name = %version.version_name, "worker generation resolved");
    validate_release_patch_checkout(&config)?;
    pipeline(&config).validate_artifacts()?;
    let compatibility = CompatibilityManifest::parse(&fs::read(&config.compatibility_manifest)?)?;
    fs::create_dir_all(&config.cache_root)?;
    if activity::ensure_key(&config.cache_root).is_err() {
        tracing::warn!("stats key unavailable; statistics queries disabled");
    }
    fs::create_dir_all(&config.work_root)?;
    let address: SocketAddr = config.listen.parse()?;
    let security = security::Security::new(config.security.clone())?;
    security.validate_listen(address)?;
    let deployment_fingerprint = deployment_fingerprint(&config)?;
    let mut state = AppState {
        config: Arc::new(config),
        compatibility: Arc::new(compatibility),
        worker: Arc::new(Semaphore::new(1)),
        challenges: Arc::new(Mutex::new(BTreeMap::new())),
        downloads: Arc::new(Mutex::new(BTreeMap::new())),
        prebuilt: None,
        deployment_fingerprint,
        retained: None,
    };
    state.retained = releases::select(&state)?;
    tracing::info!(apk = state.apk_version().version_code, generation = version.revision, "resolved APK release");
    // Keep the cache lease until this worker has drained its last connection.
    let _lease = releases::lease(&state)?;
    state.prebuilt = prepare_operator_source(&state)?.map(Arc::new);
    if std::env::var_os("GGFM_PREPARE_ONLY").is_some() {
        tracing::info!(
            prebuilt = state.prebuilt.is_some(),
            "deployment preflight complete"
        );
        return Ok(());
    }
    let app = Router::new()
        .route("/", get(index))
        .route("/admin", get(admin_page))
        .route("/healthz", get(health))
        .route("/api/v1/update", get(activity::query).post(activity::record))
        .route("/api/v1/patch", post(patch_upload))
        .route("/api/v1/prebuilt/challenge", post(issue_challenge))
        .route("/api/v1/prebuilt/prove", post(prove_challenge))
        .route("/api/v1/download/{token}", get(download).post(start_transfer))
        .with_state(state)
        .layer(axum::middleware::from_fn_with_state(
            security,
            security::protect,
        ))
        .layer(axum::middleware::from_fn(gateway::worker_guard));
    let listener = tokio::net::TcpListener::bind(address).await?;
    tracing::info!(listen = %listener.local_addr()?, "HTTP listener ready");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;
    Ok(())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("SIGTERM handler");
        tokio::select! { _ = terminate.recv() => {}, _ = tokio::signal::ctrl_c() => {} }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
    tracing::info!("draining active requests before deployment update");
}

fn validate_release_patch_checkout(config: &Config) -> Result<(), Box<dyn std::error::Error>> {
    let expected = config.versions.patch_commit.trim();
    if expected.len() != 40
        || !expected.bytes().all(|byte| byte.is_ascii_hexdigit())
        || expected.bytes().all(|byte| byte == b'0')
    {
        return Err("web deployment requires a nonzero 40-hex Patch commit".into());
    }
    let head = Command::new("git")
        .args(["-C"])
        .arg(&config.artifacts.patch_root)
        .args(["rev-parse", "HEAD"])
        .output()?;
    if !head.status.success()
        || !String::from_utf8_lossy(&head.stdout)
            .trim()
            .eq_ignore_ascii_case(expected)
    {
        return Err("Patch checkout does not match the configured commit".into());
    }
    let status = Command::new("git")
        .args(["-C"])
        .arg(&config.artifacts.patch_root)
        .args(["status", "--porcelain", "--untracked-files=no"])
        .output()?;
    if !status.status.success() || !status.stdout.is_empty() {
        return Err("Patch checkout is dirty or cannot be inspected".into());
    }
    Ok(())
}

fn deployment_fingerprint(config: &Config) -> Result<String, Box<dyn std::error::Error>> {
    let a = &config.artifacts;
    let v = &config.versions;
    // Paths, timestamps, worker executable and rollout counters are not APK inputs.
    let provenance = serde_json::to_vec(&serde_json::json!({
        "gameBuild": PatchPlan::game_build(&v.patch_commit, &v.server_version),
        "abi": v.server_abi,
        "runtime": [&a.bootstrap_dex_sha256,&a.bootstrap_so_sha256,&a.dobby_sha256,&a.server_sha256,&a.policy_sha256],
        "applicationId": config.application_id,
        "updateOrigin": config.security.public_origin,
        "signer": config.signing.fingerprint,
        "apktool": sha256_file(&config.tools.apktool_jar)?,
        "manifest": sha256_file(&config.compatibility_manifest)?,
        "additionalNativeSource": a.additional_native.as_ref().map(|extra| {
            Ok::<_, std::io::Error>((sha256_file(&extra.source_split)?, sha256_file(&extra.compatibility_manifest)?,
                &extra.bootstrap_so_sha256, &extra.dobby_sha256, &extra.server_sha256))
        }).transpose()?,
    }))?;
    let mut hash = Sha256::new();
    hash.update(provenance);
    if let Some(bundle) = &config.discord {
        bundle.validate()?;
        hash.update(serde_json::to_vec(&("discord-v1", &bundle.application_id, &bundle.large_image, &bundle.sha256))?);
    }
    Ok(hex::encode_upper(hash.finalize()))
}

fn prepare_operator_source(
    state: &AppState,
) -> Result<Option<PreparedSource>, Box<dyn std::error::Error>> {
    let Some(config) = &state.config.prebuilt else {
        return Ok(None);
    };
    let source = &config.operator_source_xapk;
    if !source.is_file() {
        tracing::info!("patch cache source absent; complete verified uploads required");
        return Ok(None);
    }
    if let Err(error) = verify_xapk(source, &state.compatibility, Limits::default()) {
        tracing::warn!(%error, "patch cache source rejected; complete verified uploads required");
        return Ok(None);
    }
    tracing::info!("warming Verified Patch Cache before serving requests");
    let (cache_key, output) = build_or_reuse(
        state,
        source,
        state.config.application_id.as_deref(),
        state.config.versions.revision,
        &|_| {},
    )?;
    let source_meta = fs::metadata(source)?;
    let output_meta = fs::metadata(&output)?;
    Ok(Some(PreparedSource {
        source: source.clone(),
        output,
        cache_key,
        source_len: source_meta.len(),
        source_modified: source_meta.modified()?,
        output_len: output_meta.len(),
        output_modified: output_meta.modified()?,
    }))
}

fn verify_prepared_metadata(prebuilt: &PreparedSource) -> Result<(), WebError> {
    for (path, length, modified) in [
        (
            &prebuilt.source,
            prebuilt.source_len,
            prebuilt.source_modified,
        ),
        (
            &prebuilt.output,
            prebuilt.output_len,
            prebuilt.output_modified,
        ),
    ] {
        let meta = fs::metadata(path).map_err(|_| {
            WebError(
                StatusCode::SERVICE_UNAVAILABLE,
                "patch cache file unavailable; restart the deployment to revalidate".into(),
            )
        })?;
        if meta.len() != length || meta.modified().ok() != Some(modified) {
            return Err(WebError(
                StatusCode::SERVICE_UNAVAILABLE,
                "patch cache file changed; restart the deployment to revalidate".into(),
            ));
        }
    }
    Ok(())
}

async fn health(State(state): State<AppState>) -> Json<Health> {
    Json(Health {
        ok: true,
        heavy_worker_limit: 1,
        prebuilt_enabled: state.prebuilt.is_some(),
        source_version: state.compatibility.source.version.clone(),
        source_sha256: state.compatibility.source.xapk_sha256.clone(),
        // Existing supervisors use revision for readiness and routing. Android
        // consumers use versionCode/versionName, which describe the signed file.
        android_version: ggfm_patcher_core::AndroidVersion {
            revision: state.generation().revision,
            ..state.apk_version()
        },
        apk_revision: state.apk_version().revision,
        components: component_versions(&state.config.versions),
        android_abis: supported_output_abis(&state),
        discord_available: state.config.discord.is_some(),
    })
}

fn component_versions(versions: &VersionConfig) -> serde_json::Value {
    let lock: serde_json::Value = serde_json::from_str(include_str!("../../../config/upstream-patch.json")).expect("reviewed upstream lock");
    let date = |commit: &str, recorded: &Option<String>, expected: &serde_json::Value, fallback: &serde_json::Value| {
        recorded.clone().or_else(|| (expected.as_str() == Some(commit)).then(|| fallback.as_str().map(str::to_owned)).flatten())
    };
    serde_json::json!({
        "server": {"commit": versions.server_version, "sourceUpdatedAt": date(&versions.server_version, &versions.server_updated_at, &lock["serverCommit"], &lock["serverUpdatedAt"])},
        "patch": {"commit": versions.patch_commit, "sourceUpdatedAt": date(&versions.patch_commit, &versions.patch_updated_at, &lock["commit"], &lock["patchUpdatedAt"])},
        "patcher": {"commit": env!("GGFM_SOURCE_COMMIT"), "sourceUpdatedAt": env!("GGFM_SOURCE_UPDATED_AT")}
    })
}

#[cfg(test)]
#[test]
fn component_dates_never_follow_an_unrelated_upstream_release() {
    let mut config: Config = serde_json::from_str(include_str!("../../../config/patcher.example.json")).unwrap();
    let lock: serde_json::Value = serde_json::from_str(include_str!("../../../config/upstream-patch.json")).unwrap();
    config.versions.patch_commit = lock["commit"].as_str().unwrap().into();
    config.versions.server_version = lock["serverCommit"].as_str().unwrap().into();
    let matched = component_versions(&config.versions);
    assert_eq!(matched["patch"]["sourceUpdatedAt"], lock["patchUpdatedAt"]);
    assert_eq!(matched["server"]["sourceUpdatedAt"], lock["serverUpdatedAt"]);
    config.versions.server_version = "a".repeat(40);
    config.versions.patch_commit = "b".repeat(40);
    let changed = component_versions(&config.versions);
    assert!(changed["server"]["sourceUpdatedAt"].is_null());
    assert!(changed["patch"]["sourceUpdatedAt"].is_null());
    config.versions.server_updated_at = Some("2027-01-02T03:04:05Z".into());
    assert_eq!(component_versions(&config.versions)["server"]["sourceUpdatedAt"], "2027-01-02T03:04:05Z");
    assert_eq!(changed["patcher"]["commit"], env!("GGFM_SOURCE_COMMIT"));
}

fn supported_output_abis(state: &AppState) -> serde_json::Value {
    if state.config.artifacts.additional_native.is_some() {
        serde_json::json!(["arm64-v8a", "armeabi-v7a"])
    } else { serde_json::json!([state.compatibility.source.abi]) }
}

async fn update_info(State(state): State<AppState>) -> Json<serde_json::Value> {
    let version = state.apk_version();
    Json(serde_json::json!({
        "schema": 1,
        "applicationId": state.config.application_id.as_deref()
            .unwrap_or(&state.compatibility.output.application_id),
        "signerSha256": state.config.signing.fingerprint,
        "gameBuild": PatchPlan::game_build(&state.config.versions.patch_commit, &state.config.versions.server_version),
        "androidAbi": state.compatibility.source.abi,
        "androidAbis": supported_output_abis(&state),
        "versionCode": version.version_code,
        "versionName": version.version_name,
    }))
}

// Only the sign-in form is public. Reports require a bearer key on every read.
async fn admin_page() -> Response {
    ([
        (header::CONTENT_SECURITY_POLICY, "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::CACHE_CONTROL, "private, no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ], Html(include_str!("../../../web/admin.html"))).into_response()
}

async fn index(State(state): State<AppState>, uri: axum::http::Uri) -> Response {
    match uri.query() {
        Some("ggfm-admin=1") => return admin_page().await,
        Some("ggfm-sw=1" | "ggfm-sw=2" | "ggfm-sw=3") => return ([
            (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ], concat!(include_str!("../../../web/sha256.js"), "\n", include_str!("../../../web/download-sw.js"))).into_response(),
        Some(q) if q.starts_with("ggfm-part=") => {
            return match edge::part(state.config.cache_root.clone(), q).await {
                Ok(response) => response, Err(error) => error.into_response(),
            };
        }
        _ => {}
    }
    (
        [
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'self'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; worker-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'",
            ),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Html(include_str!("../../../web/index.html").replace("/* SHA256_INLINE */", include_str!("../../../web/sha256.js"))),
    )
        .into_response()
}

async fn patch_upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    request: Request,
) -> Result<Response, WebError> {
    if state.prebuilt.is_some() {
        return Err(WebError(
            StatusCode::CONFLICT,
            "complete the file possession check to use Verified Patch Cache".into(),
        ));
    }
    let permit = state.worker.clone().try_acquire_owned().map_err(|_| {
        WebError(
            StatusCode::SERVICE_UNAVAILABLE,
            "worker busy; retry later".into(),
        )
    })?;
    let requested_id = optional_header(&headers, "x-ggfm-application-id")?;
    if requested_id.is_some() && requested_id != state.config.application_id {
        return Err(WebError(
            StatusCode::BAD_REQUEST,
            "application ID is fixed by the deployment".into(),
        ));
    }
    let application_id = state.config.application_id.clone();
    let temp = tempfile::Builder::new()
        .prefix("ggfm-upload-")
        .tempdir_in(&state.config.work_root)
        .map_err(internal)?;
    let source = temp.path().join("source.xapk");
    tokio::time::timeout(
        Duration::from_secs(600),
        stream_request_body(
            request.into_body(),
            &source,
            Limits::default().max_xapk_bytes,
        ),
    )
    .await
    .map_err(|_| WebError(StatusCode::REQUEST_TIMEOUT, "upload timed out".into()))??;

    // Reject bad uploads before committing HTTP 200 so admission and failure
    // accounting are identical for streamed and legacy callers.
    let compatibility = state.compatibility.clone();
    let (permit, temp, source) = tokio::task::spawn_blocking(move || {
        verify_xapk(&source, &compatibility, Limits::default()).map_err(|_| {
            WebError(StatusCode::UNPROCESSABLE_ENTITY, "unsupported or invalid XAPK".into())
        })?;
        Ok::<_, WebError>((permit, temp, source))
    }).await.map_err(internal)??;

    let streaming = headers.get(header::ACCEPT).is_some_and(|v| v == "application/x-ndjson");
    let (tx, rx) = tokio::sync::mpsc::channel(32);
    let worker = state.clone();
    let job = tokio::task::spawn_blocking(move || {
        // The worker owns both until completion, even on disconnect.
        let (_permit, _upload) = (permit, temp);
        let start = std::time::Instant::now();
        build_or_reuse(&worker, &source, application_id.as_deref(),
            worker.config.versions.revision, &|stage| {
                if streaming {
                    let _ = tx.try_send((stage, start.elapsed().as_millis() as u64));
                }
            }).map(|pair| (pair, start.elapsed().as_millis() as u64)).map_err(internal)
    });
    let finish = async move {
        let ((key, path), ms) = job.await.map_err(internal)??;
        Ok::<_, WebError>((grant_download(&state, key, path).await?.0, ms))
    };
    if !streaming {
        return Ok(Json(finish.await?.0).into_response());
    }
    Ok(build_stream(rx, finish))
}

fn build_stream(
    rx: tokio::sync::mpsc::Receiver<(BuildStage, u64)>,
    finish: impl std::future::Future<Output = Result<(PatchReady, u64), WebError>> + Send + 'static,
) -> Response {
    use futures_util::stream;
    use serde_json::json;
    let steps = stream::unfold(rx, |mut rx| async move {
        let (stage, ms) = rx.recv().await?;
        Some((json!({"stage":stage,"ms":ms}), rx))
    });
    let end = stream::once(async move {
        match finish.await {
            Ok((ready, ms)) => json!({"ready":ready,"ms":ms}),
            Err(WebError(status, reason)) => {
                tracing::error!(%status, diagnostic = %reason, "patch stream failed");
                json!({"failed":true,"status":status.as_u16()})
            }
        }
    });
    let body = Body::from_stream(steps.chain(end).map(|event|
        Ok::<_, std::convert::Infallible>(format!("{event}\n"))));
    ([("content-type", "application/x-ndjson"), ("x-accel-buffering", "no")], body).into_response()
}

async fn issue_challenge(
    State(state): State<AppState>,
    Json(request): Json<ChallengeRequest>,
) -> Result<Json<ChunkChallenge>, WebError> {
    let prebuilt = state.prebuilt.as_ref().ok_or_else(|| {
        WebError(
            StatusCode::NOT_FOUND,
            "Verified Patch Cache is disabled".into(),
        )
    })?;
    if !request
        .source_sha256
        .eq_ignore_ascii_case(&state.compatibility.source.xapk_sha256)
    {
        return Err(WebError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "unsupported source hash".into(),
        ));
    }
    verify_prepared_metadata(prebuilt)?;
    let mut challenges = state.challenges.lock().await;
    challenges.retain(|_, challenge| challenge.expires_at() >= unix_now());
    if challenges.len() >= 128 {
        return Err(WebError(
            StatusCode::TOO_MANY_REQUESTS,
            "challenge capacity reached; retry later".into(),
        ));
    }
    let (challenge_state, mut challenge) =
        ChallengeState::issue(&prebuilt.source, 64 * 1024, 8, unix_now(), 180)
            .map_err(|error| WebError(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?;
    challenge.nonce = gateway::tag_token(&challenge.nonce);
    challenges.insert(challenge.nonce.clone(), challenge_state);
    Ok(Json(challenge))
}

async fn prove_challenge(
    State(state): State<AppState>,
    Json(mut request): Json<ProofRequest>,
) -> Result<Json<PatchReady>, WebError> {
    let prebuilt = state.prebuilt.as_ref().ok_or_else(|| {
        WebError(
            StatusCode::NOT_FOUND,
            "Verified Patch Cache is disabled".into(),
        )
    })?;
    let challenge = state
        .challenges
        .lock()
        .await
        .remove(&request.proof.nonce)
        .ok_or_else(|| {
            WebError(
                StatusCode::BAD_REQUEST,
                "unknown or consumed challenge".into(),
            )
        })?;
    request.proof.nonce = gateway::untag_token(&request.proof.nonce).to_owned();
    challenge
        .verify(&request.proof, unix_now())
        .map_err(proof_error)?;
    verify_prepared_metadata(prebuilt)?;
    grant_download(&state, prebuilt.cache_key.clone(), prebuilt.output.clone()).await
}

fn proof_error(error: ChallengeError) -> WebError {
    let status = match error {
        ChallengeError::Expired => StatusCode::GONE,
        _ => StatusCode::UNAUTHORIZED,
    };
    WebError(status, error.to_string())
}

// Redeem once before exposing a URL to browser navigation or a download
// manager. Probes and retries use a separate, artifact-scoped capability
// with the original deadline. Rotation keeps the grant table bounded.
async fn start_transfer(
    State(state): State<AppState>,
    AxumPath(token): AxumPath<String>,
    uri: axum::http::Uri,
) -> Result<Json<serde_json::Value>, WebError> {
    let next = gateway::tag_token(&random_token()?);
    let mut downloads = state.downloads.lock().await;
    let grant = downloads.get(&token).filter(|grant| !grant.transfer)
        .ok_or_else(|| WebError(StatusCode::NOT_FOUND, "unknown or consumed download token".into()))?;
    if unix_now() > grant.expires_at {
        return Err(WebError(StatusCode::GONE, "download grant expired".into()));
    }
    let mut transfer = DownloadGrant { transfer: true, ..grant.clone() };
    let query = uri.query();
    let discord = query.is_some_and(|q| q.ends_with("&discord=1"));
    if discord {
        if state.config.discord.is_none() {
            return Err(WebError(StatusCode::BAD_REQUEST, "Discord unavailable".into()));
        }
        transfer.path = discord_path(&grant.path);
        transfer.suffix = "-discord";
    }
    let requested = match query.map(|q| q.strip_suffix("&discord=1").unwrap_or(q)) {
        None | Some("abi=standard") => None,
        Some("abi=arm64-v8a") => Some(("arm64-v8a", "-arm64-v8a")),
        Some("abi=armeabi-v7a") => Some(("armeabi-v7a", "-armeabi-v7a")),
        _ => return Err(WebError(StatusCode::BAD_REQUEST, "invalid package architecture".into())),
    };
    if let Some((abi, suffix)) = requested {
        if state.config.artifacts.additional_native.is_some() {
            transfer.path = variant_path(&transfer.path, abi);
        } else if !supported_output_abis(&state).as_array().unwrap().iter().any(|value| value == abi) {
            return Err(WebError(StatusCode::BAD_REQUEST, "architecture unavailable".into()));
        }
        if !transfer.path.is_file() {
            return Err(WebError(StatusCode::SERVICE_UNAVAILABLE, "package unavailable".into()));
        }
        transfer.suffix = match (discord, abi) {
            (true, "arm64-v8a") => "-discord-arm64-v8a",
            (true, "armeabi-v7a") => "-discord-armeabi-v7a",
            _ => suffix,
        };
    }
    // Use the chosen variant, not the source XAPK or an unrelated standard APK.
    let sha256 = fs::read_to_string(transfer.path.with_extension("sha256")).map_err(internal)?;
    let sha256 = sha256.trim().to_ascii_uppercase();
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(internal("invalid signed APK digest"));
    }
    downloads.remove(&token);
    downloads.insert(next.clone(), transfer);
    Ok(Json(serde_json::json!({
        "downloadToken": next,
        "apkSha256": sha256,
        "signerSha256": state.config.signing.fingerprint,
        "discord": discord,
        "abi": requested.map(|(abi, _)| abi).unwrap_or("standard"),
    })))
}

// Without a service worker the browser saves the HTTP response directly. Withhold
// its final bytes until the signed artifact's sidecar matches the exact stream.
async fn checked_download(file: tokio::fs::File, path: &Path, length: u64) -> Result<Body, WebError> {
    if length == 0 {
        return Err(internal("empty signed APK"));
    }
    let sidecar = tokio::fs::read_to_string(path.with_extension("sha256")).await.map_err(internal)?;
    let mut expected = [0u8; 32];
    hex::decode_to_slice(sidecar.trim(), &mut expected).map_err(internal)?;
    let stream = futures_util::stream::try_unfold(
        (file, length, Sha256::new()),
        move |(mut file, left, mut digest)| async move {
            if left == 0 { return Ok(None); }
            let mut bytes = vec![0; left.min(128 * 1024) as usize];
            file.read_exact(&mut bytes).await?;
            digest.update(&bytes);
            let remaining = left - bytes.len() as u64;
            if remaining == 0 && digest.finalize_reset()[..] != expected {
                tracing::error!("signed APK failed SHA-256 verification during download");
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "APK checksum mismatch"));
            }
            Ok(Some((bytes, (file, remaining, digest))))
        },
    );
    Ok(Body::from_stream(stream))
}

async fn download(
    State(state): State<AppState>,
    AxumPath(token): AxumPath<String>,
    uri: axum::http::Uri,
) -> Result<Response, WebError> {
    let grant = {
        let mut downloads = state.downloads.lock().await;
        if downloads.get(&token).is_some_and(|grant| grant.transfer) {
            downloads.get(&token).cloned()
        } else {
            downloads.remove(&token)
        }
    }.ok_or_else(|| {
        WebError(
            StatusCode::NOT_FOUND,
            "unknown or consumed download token".into(),
        )
    })?;
    if unix_now() > grant.expires_at || !grant.path.is_file() {
        return Err(WebError(StatusCode::GONE, "download grant expired".into()));
    }
    if let Some(prebuilt) = &state.prebuilt {
        verify_prepared_metadata(prebuilt)?;
    }
    let file = tokio::fs::File::open(&grant.path).await.map_err(internal)?;
    let length = file.metadata().await.map_err(internal)?.len();
    let version = state.apk_version();
    if uri.query() == Some("ggfm-manifest=1") {
        return tokio::task::spawn_blocking(move || edge::manifest(&grant.path, length, version.version_code, grant.suffix))
            .await.map_err(internal)?;
    }
    let disposition = format!("attachment; filename=Guitar-Girl-Fan-Memorial-Build-{}{}.apk", version.version_code, grant.suffix);
    let mut response = (
        [
            (header::CONTENT_TYPE, "application/vnd.android.package-archive"),
            (
                header::CONTENT_DISPOSITION,
                disposition.as_str(),
            ),
        ],
        checked_download(file, &grant.path, length).await?,
    )
        .into_response();
    // A stream timeout/disconnect must be detected as an incomplete download,
    // never a successfully completed (but truncated) APK.
    response.headers_mut().insert(
        header::CONTENT_LENGTH,
        length.to_string().parse().map_err(internal)?,
    );
    Ok(response)
}

fn build_or_reuse(
    state: &AppState,
    source: &Path,
    application_id: Option<&str>,
    revision: u32,
    progress: &dyn Fn(BuildStage),
) -> Result<(String, PathBuf), String> {
    progress(BuildStage::CheckSource);
    // Shared across blue/green processes, including patch cache warmups. The
    // open file owns the OS lock through success, errors and cancellation.
    let _global_build = gateway::build_lock().map_err(|error| error.to_string())?;
    let verified = verify_xapk(source, &state.compatibility, Limits::default())
        .map_err(|error| error.to_string())?;
    let versions = ArtifactVersions {
        patch_commit: state.config.versions.patch_commit.clone(),
        patch_version: state.config.versions.patch_version.clone(),
        server_version: state.config.versions.server_version.clone(),
        server_sha256: state.config.artifacts.server_sha256.clone(),
        server_abi: state.config.versions.server_abi,
        signer_fingerprint: state.config.signing.fingerprint.clone(),
    };
    let mut plan = PatchPlan::create(&verified, &state.compatibility, &versions, application_id)
        .map_err(|error| error.to_string())?;
    plan.update_origin = state.config.security.public_origin.clone();
    plan.deployment_revision = state.config.versions.deployment_revision;
    plan.cache_key = state.apk_key();
    let output = state.apk_root().join(format!("{}.apk", plan.cache_key));
    if state.retained.is_some() && !state.complete_set(&output) {
        return Err("retained APK set missing; restart worker to prepare a new release".into());
    }
    let prepare = |output: &Path, builder: Pipeline| -> Result<(), String> {
        let checksum = output.with_extension("sha256");
        if output.exists() {
            progress(BuildStage::CheckCache);
            let expected = fs::read_to_string(&checksum)
                .map_err(|_| "cached APK has no verified SHA-256 sidecar".to_owned())?;
            let actual = sha256_file(output).map_err(|error| error.to_string())?;
            if !actual.eq_ignore_ascii_case(expected.trim()) {
                return Err("cached APK failed its SHA-256 sidecar check".into());
            }
        } else {
            builder
                .run_with_progress(
                    source,
                    &state.compatibility,
                    &verified,
                    &plan,
                    output,
                    revision,
                    progress,
                )
                .map_err(|error| error.to_string())?;
            progress(BuildStage::Checksum);
            let digest = sha256_file(&output).map_err(|error| error.to_string())?;
            write_checksum_noclobber(&checksum, &digest)?;
        }
        if state.config.artifacts.additional_native.is_some() {
            for abi in ["armeabi-v7a", "arm64-v8a"] {
                progress(if abi == "armeabi-v7a" { BuildStage::Arm32 } else { BuildStage::Arm64 });
                prepare_variant(output, abi, &builder, &plan, revision)?;
            }
        }
        Ok(())
    };
    prepare(&output, pipeline(&state.config))?;
    if let Some(bundle) = &state.config.discord {
        let mut builder = pipeline(&state.config);
        builder.artifacts.discord = Some(bundle.clone());
        prepare(&discord_path(&output), builder)?;
    }
    progress(BuildStage::Publish);
    releases::publish(state).map_err(|e| e.to_string())?;
    Ok((plan.cache_key, output))
}

fn discord_path(source: &Path) -> PathBuf {
    variant_path(source, "discord-v1")
}

fn variant_path(source: &Path, abi: &str) -> PathBuf {
    let key = format!("single-apk-v1/{}/{abi}", source.file_stem().unwrap().to_string_lossy());
    source.with_file_name(format!("{}.apk", hex::encode_upper(Sha256::digest(key))))
}

// Called under the shared build lock. Publish the digest first, so a killed
// worker can reconstruct an interrupted variant without trusting partial data.
fn prepare_variant(source: &Path, abi: &str, pipeline: &Pipeline, plan: &PatchPlan, revision: u32) -> Result<(), String> {
    let path = variant_path(source, abi);
    let side = path.with_extension("sha256");
    let error = |e: std::io::Error| e.to_string();
    if path.exists() {
        let digest = sha256_file(&path).map_err(|e| e.to_string())?;
        if !digest.eq_ignore_ascii_case(fs::read_to_string(side).map_err(error)?.trim()) {
            return Err("single-ABI cache checksum mismatch".into());
        }
        return Ok(());
    }
    let temp = tempfile::tempdir_in(path.parent().unwrap()).map_err(error)?;
    let staged = temp.path().join("signed.apk");
    pipeline.apk_variant(source, &staged, abi, plan, revision).map_err(|e| e.to_string())?;
    let digest = sha256_file(&staged).map_err(|e| e.to_string())?;
    if side.exists() {
        if !digest.eq_ignore_ascii_case(fs::read_to_string(&side).map_err(error)?.trim()) {
            return Err("single-ABI recovery checksum mismatch".into());
        }
    } else {
        write_checksum_noclobber(&side, &digest)?;
    }
    fs::rename(staged, path).map_err(error)
}

fn write_checksum_noclobber(path: &Path, digest: &str) -> Result<(), String> {
    use std::io::Write;
    let parent = path.parent().ok_or("checksum path has no parent")?;
    let mut temporary =
        tempfile::NamedTempFile::new_in(parent).map_err(|error| error.to_string())?;
    temporary
        .write_all(digest.as_bytes())
        .and_then(|_| temporary.as_file_mut().sync_all())
        .map_err(|error| error.to_string())?;
    temporary
        .persist_noclobber(path)
        .map_err(|error| error.error.to_string())?;
    Ok(())
}

fn pipeline(config: &Config) -> Pipeline {
    Pipeline {
        tools: Toolchain {
            java: config.tools.java.clone(),
            apktool_jar: config.tools.apktool_jar.clone(),
            python: config.tools.python.clone(),
            aapt2: config.tools.aapt2.clone(),
            zipalign: config.tools.zipalign.clone(),
            apksigner: config.tools.apksigner.clone(),
        },
        artifacts: PatchArtifacts {
            discord: None,
            additional_native: config.artifacts.additional_native.clone(),
            patch_root: config.artifacts.patch_root.clone(),
            bootstrap_dex: config.artifacts.bootstrap_dex.clone(),
            bootstrap_dex_sha256: config.artifacts.bootstrap_dex_sha256.clone(),
            bootstrap_so: config.artifacts.bootstrap_so.clone(),
            bootstrap_so_sha256: config.artifacts.bootstrap_so_sha256.clone(),
            dobby_so: config.artifacts.dobby_so.clone(),
            dobby_sha256: config.artifacts.dobby_sha256.clone(),
            server_so: config.artifacts.server_so.clone(),
            server_sha256: config.artifacts.server_sha256.clone(),
            policy_manifest: config.artifacts.policy_manifest.clone(),
            policy_sha256: config.artifacts.policy_sha256.clone(),
        },
        signing: SigningConfig {
            keystore: config.signing.keystore.clone(),
            alias: config.signing.alias.clone(),
            store_password_env: config.signing.store_password_env.clone(),
            key_password_env: config.signing.key_password_env.clone(),
        },
        work_root: config.work_root.clone(),
        limits: Limits::default(),
    }
}

async fn stream_request_body(body: Body, output: &Path, maximum: u64) -> Result<(), WebError> {
    let mut output = tokio::fs::File::create(output).await.map_err(internal)?;
    let mut stream = body.into_data_stream();
    let mut total = 0_u64;
    while let Some(chunk) = tokio::time::timeout(Duration::from_secs(30), stream.next())
        .await
        .map_err(|_| WebError(StatusCode::REQUEST_TIMEOUT, "upload stalled".into()))?
    {
        let chunk = chunk.map_err(|error| WebError(StatusCode::BAD_REQUEST, error.to_string()))?;
        total = total.saturating_add(chunk.len() as u64);
        if total > maximum {
            return Err(WebError(
                StatusCode::PAYLOAD_TOO_LARGE,
                "XAPK exceeds upload limit".into(),
            ));
        }
        output.write_all(&chunk).await.map_err(internal)?;
    }
    output.flush().await.map_err(internal)?;
    Ok(())
}

async fn grant_download(
    state: &AppState,
    cache_key: String,
    path: PathBuf,
) -> Result<Json<PatchReady>, WebError> {
    let token = gateway::tag_token(&random_token()?);
    let expires_at = unix_now() + 600;
    let mut downloads = state.downloads.lock().await;
    downloads.retain(|_, grant| grant.expires_at >= unix_now());
    if downloads.len() >= 256 {
        return Err(WebError(
            StatusCode::TOO_MANY_REQUESTS,
            "download capacity reached; retry later".into(),
        ));
    }
    downloads.insert(token.clone(), DownloadGrant { path, expires_at, transfer: false, suffix: "" });
    Ok(Json(PatchReady {
        transfer_supported: true,
        cache_key,
        download_token: token,
        expires_at,
    }))
}

fn optional_header(headers: &HeaderMap, name: &str) -> Result<Option<String>, WebError> {
    headers
        .get(name)
        .map(|value| value.to_str().map(str::to_owned))
        .transpose()
        .map_err(|_| WebError(StatusCode::BAD_REQUEST, format!("invalid {name} header")))
}

fn random_token() -> Result<String, WebError> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| {
        WebError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "randomness unavailable".into(),
        )
    })?;
    Ok(hex::encode(bytes))
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn internal(error: impl std::fmt::Display) -> WebError {
    WebError(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_proof_expiry_is_not_an_authentication_failure() {
        assert_eq!(proof_error(ChallengeError::Expired).0, StatusCode::GONE);
        assert_eq!(
            proof_error(ChallengeError::ProofMismatch).0,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn build_stream_emits_steps_before_finish_and_keeps_errors_private() {
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let response = build_stream(rx, async { Err(internal("private/path")) });
        assert_eq!(response.headers()["x-accel-buffering"], "no");
        let mut stream = response.into_body().into_data_stream();
        tx.send((BuildStage::ValidateApk, 45)).await.unwrap();
        let first = tokio::time::timeout(Duration::from_secs(2), stream.next())
            .await.unwrap().unwrap().unwrap();
        assert!(first.ends_with(b"\n"));
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&first).unwrap(),
            serde_json::json!({"stage":"validateApk","ms":45}));
        drop(tx);
        let last = stream.next().await.unwrap().unwrap();
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&last).unwrap(),
            serde_json::json!({"failed":true,"status":500}));
        assert!(stream.next().await.is_none());
    }

    #[tokio::test]
    async fn build_stream_returns_download_grant_only_at_the_end() {
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        tx.send((BuildStage::Publish, 77)).await.unwrap();
        drop(tx);
        let response = build_stream(rx, async {
            Ok((PatchReady { transfer_supported: true, cache_key: "key".into(),
                download_token: "grant".into(), expires_at: 120 }, 90))
        });
        let mut stream = response.into_body().into_data_stream();
        let first = stream.next().await.unwrap().unwrap();
        assert!(!String::from_utf8_lossy(&first).contains("grant"));
        let last = stream.next().await.unwrap().unwrap();
        let event: serde_json::Value = serde_json::from_slice(&last).unwrap();
        assert_eq!(event["ready"]["downloadToken"], "grant");
        assert_eq!(event["ms"], 90);
    }

    fn test_state(dir: &Path) -> AppState {
        let mut config: Config =
            serde_json::from_str(include_str!("../../../config/patcher.example.json")).unwrap();
        config.work_root = dir.join("work");
        config.cache_root = dir.join("cache");
        config.prebuilt = None;
        config.versions.revision = ggfm_patcher_core::AndroidVersion::resolve(0)
            .or_else(|_| ggfm_patcher_core::AndroidVersion::resolve(1))
            .unwrap()
            .revision;
        fs::create_dir_all(&config.work_root).unwrap();
        fs::create_dir_all(&config.cache_root).unwrap();
        AppState {
            config: Arc::new(config),
            compatibility: Arc::new(
                CompatibilityManifest::parse(include_bytes!(
                    "../../../patch/compatibility/8.0.0.json"
                ))
                .unwrap(),
            ),
            worker: Arc::new(Semaphore::new(1)),
            challenges: Arc::new(Mutex::new(BTreeMap::new())),
            downloads: Arc::new(Mutex::new(BTreeMap::new())),
            prebuilt: None,
            deployment_fingerprint: "synthetic-test".into(),
            retained: None,
        }
    }

    #[tokio::test]
    async fn web_rollout_keeps_signed_set_and_android_identity() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = test_state(dir.path());
        let base = state.generation().revision;
        let cfg = Arc::make_mut(&mut state.config);
        let input = dir.path().join("fixture");
        fs::write(&input,b"fixture").unwrap();
        cfg.compatibility_manifest = input.clone();
        cfg.tools.apktool_jar = input.clone();
        cfg.artifacts.additional_native = Some(ggfm_patcher_core::NativeSupplement {
            source_split: input.clone(), compatibility_manifest: input.clone(),
            bootstrap_so: input.clone(), bootstrap_so_sha256: "1".repeat(64),
            dobby_so: input.clone(), dobby_sha256: "2".repeat(64),
            server_so: input, server_sha256: "3".repeat(64),
        });
        state.deployment_fingerprint = deployment_fingerprint(cfg).unwrap();
        assert!(releases::select(&state).unwrap().is_none());
        let key = state.apk_key();
        let path = state.apk_root().join(format!("{key}.apk"));
        let variant = variant_path(&path,"armeabi-v7a");
        for file in [&path,&variant,&variant_path(&path,"arm64-v8a")] {
            fs::write(file,b"signed").unwrap();
            fs::write(file.with_extension("sha256"),hex::encode(Sha256::digest(b"signed"))).unwrap();
        }
        releases::publish(&state).unwrap();
        for offset in [1,1,2] {
            let cfg = Arc::make_mut(&mut state.config);
            cfg.versions.deployment_revision = Some(base+offset);
            cfg.versions.patch_updated_at = Some("changed timestamp".into());
            cfg.artifacts.patch_root = "another/checkout".into();
            cfg.artifacts.bootstrap_dex = "another/classes.dex".into();
            state.deployment_fingerprint = deployment_fingerprint(cfg).unwrap();
            state.retained = releases::select(&state).unwrap();
            assert_eq!(state.apk_key(),key);
            let Json(status) = health(State(state.clone())).await;
            assert_eq!(status.android_version.revision,base+offset);
            assert_eq!(status.apk_revision,base);
            assert_eq!(status.android_version.version_code,800000+base);
            assert_eq!(update_info(State(state.clone())).await.0["versionCode"],800000+base);
            let grant = grant_download(&state,key.clone(),path.clone()).await.unwrap().0;
            let res = download(State(state.clone()),AxumPath(grant.download_token),"/".parse().unwrap()).await.unwrap();
            assert!(res.headers()[header::CONTENT_DISPOSITION].to_str().unwrap().ends_with(&format!("-{}.apk",800000+base)));
            releases::publish(&state).unwrap();
        }
        let cfg = Arc::make_mut(&mut state.config);
        cfg.versions.deployment_revision = Some(base+3);
        for mutate in 0..5 {
            let mut changed=cfg.clone();
            match mutate {
                0 => changed.versions.patch_commit="a".repeat(40),
                1 => changed.versions.server_version="new server".into(),
                2 => changed.signing.fingerprint="B".repeat(64),
                3 => changed.security.public_origin=Some("https://other.example".into()),
                _ => changed.artifacts.additional_native.as_mut().unwrap().server_sha256="F".repeat(64),
            }
            assert_ne!(deployment_fingerprint(&changed).unwrap(),state.deployment_fingerprint);
        }
        fs::remove_file(variant).unwrap();
        assert!(releases::select(&state).unwrap().is_none());
        state.deployment_fingerprint="different build".into();
        state.retained=releases::select(&state).unwrap();
        assert_eq!(state.apk_version().revision,base+3);
        assert_ne!(state.apk_key(),key);
    }

    #[tokio::test]
    async fn only_an_unused_grant_can_redeem_a_key_and_only_sealed_parts_can_be_cached() {
        use aes_gcm::{Aes256Gcm, KeyInit, Nonce, aead::AeadInPlace};
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let cache = "A".repeat(64);
        let file = state.config.cache_root.join(format!("{cache}.apk"));
        let plain = b"private signed test package";
        fs::write(&file, plain).unwrap();
        fs::write(file.with_extension("sha256"), hex::encode(Sha256::digest(plain))).unwrap();
        let Json(grant) = grant_download(&state, cache.clone(), file.clone()).await.unwrap();
        let redeem = |t: String| download(State(state.clone()), AxumPath(t), "/?ggfm-manifest=1".parse().unwrap());
        let response = redeem(grant.download_token.clone()).await.unwrap();
        let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
        let manifest: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(redeem(grant.download_token).await.unwrap_err().0, StatusCode::NOT_FOUND);
        assert_eq!(manifest["sha256"], hex::encode_upper(Sha256::digest(plain)));
        let generation = manifest["generation"].as_str().unwrap();
        let query = format!("ggfm-part={cache}.{generation}.0");
        let response = edge::part(state.config.cache_root.clone(), &query).await.unwrap();
        assert!(edge::may_cache(&format!("/?{query}").parse().unwrap(), &response));
        assert!(!edge::may_cache(&"/api/v1/download/secret".parse().unwrap(), &response));
        let mut sealed = axum::body::to_bytes(response.into_body(), 1024).await.unwrap().to_vec();
        assert_eq!(sealed.len(), plain.len()+16);
        assert_ne!(&sealed[..plain.len()], plain);
        let key = hex::decode(manifest["key"].as_str().unwrap()).unwrap();
        Aes256Gcm::new_from_slice(&key).unwrap().decrypt_in_place(Nonce::from_slice(&[0;12]), &[], &mut sealed).unwrap();
        assert_eq!(sealed, plain);
        let Json(next) = grant_download(&state, cache.clone(), file).await.unwrap();
        let next = redeem(next.download_token).await.unwrap();
        assert_eq!(axum::body::to_bytes(next.into_body(), 4096).await.unwrap(), body);
        for invalid in [format!("{query}0"), format!("{query}&extra=1"), query.replace(generation, &"0".repeat(64)),
                        format!("ggfm-part=../private.{generation}.0"), format!("ggfm-part={cache}.{generation}.1")] {
            assert_eq!(edge::part(state.config.cache_root.clone(), &invalid).await.unwrap_err().0, StatusCode::NOT_FOUND);
        }
    }

    #[tokio::test]
    async fn a_verified_transfer_survives_manifest_probe_and_download_manager_retry() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let cache = "B".repeat(64);
        let file = state.config.cache_root.join(format!("{cache}.apk"));
        let bytes = b"signed package";
        fs::write(&file, bytes).unwrap();
        fs::write(file.with_extension("sha256"), hex::encode(Sha256::digest(bytes))).unwrap();
        let Json(grant) = grant_download(&state, cache, file).await.unwrap();
        let exchange = |t: String| start_transfer(State(state.clone()), AxumPath(t), "/".parse().unwrap());
        let Json(result) = exchange(grant.download_token.clone()).await.unwrap();
        let link = result["downloadToken"].as_str().unwrap().to_owned();
        assert_eq!(exchange(grant.download_token).await.unwrap_err().0, StatusCode::NOT_FOUND);
        assert_eq!(exchange(link.clone()).await.unwrap_err().0, StatusCode::NOT_FOUND);
        let get = |uri: &str| download(State(state.clone()), AxumPath(link.clone()), uri.parse().unwrap());
        for _ in 0..2 {
            assert_eq!(get("/?ggfm-manifest=1").await.unwrap().status(), StatusCode::OK);
            let response = get("/").await.unwrap();
            assert_eq!(axum::body::to_bytes(response.into_body(), 128).await.unwrap().as_ref(), bytes);
        }
        state.downloads.lock().await.get_mut(&link).unwrap().expires_at = unix_now() - 1;
        assert_eq!(get("/").await.unwrap_err().0, StatusCode::GONE);
    }

    #[tokio::test]
    async fn dual_abi_grants_remain_bound_to_the_selected_signed_variant() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = test_state(dir.path());
        Arc::make_mut(&mut state.config).artifacts.additional_native = Some(ggfm_patcher_core::NativeSupplement {
            source_split: "fixture".into(), compatibility_manifest: "fixture".into(),
            bootstrap_so: "fixture".into(), bootstrap_so_sha256: "0".repeat(64),
            dobby_so: "fixture".into(), dobby_sha256: "0".repeat(64),
            server_so: "fixture".into(), server_sha256: "0".repeat(64),
        });
        let cache = "A".repeat(64);
        let source = dir.path().join(format!("{cache}.apk"));
        Arc::make_mut(&mut state.config).discord = Some(ggfm_patcher_core::DiscordBundle {
            application_id: "1111111111111111111".into(), large_image: String::new(),
            directory: dir.path().into(), sha256: Default::default(),
        });
        for rpc in [false,true] {
            let suffix = if rpc { "&discord=1" } else { "" };
            let base = if rpc { discord_path(&source) } else { source.clone() };
            for abi in ["standard", "armeabi-v7a", "arm64-v8a"] {
                let path = if abi == "standard" { base.clone() } else { variant_path(&base, abi) };
                let payload = format!("{abi}{suffix}");
                fs::write(&path, &payload).unwrap();
                fs::write(path.with_extension("sha256"), hex::encode(Sha256::digest(&payload))).unwrap();
                let Json(grant) = grant_download(&state, cache.clone(), source.clone()).await.unwrap();
                let Json(result) = start_transfer(State(state.clone()), AxumPath(grant.download_token),
                    format!("/?abi={abi}{suffix}").parse().unwrap()).await.unwrap();
                assert_eq!(result["abi"], abi);
                assert_eq!(result["discord"], rpc);
                let link = result["downloadToken"].as_str().unwrap().to_owned();
                let response = download(State(state.clone()), AxumPath(link.clone()),
                    "/?ggfm-manifest=1".parse().unwrap()).await.unwrap();
                let body = axum::body::to_bytes(response.into_body(), 2048).await.unwrap();
                let meta: serde_json::Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(meta["suffix"].as_str().unwrap().starts_with("-discord"),rpc);
                assert_eq!(result["apkSha256"], meta["sha256"]);
                assert_eq!(result["signerSha256"], state.config.signing.fingerprint);
                assert_eq!(meta["cache"], path.file_stem().unwrap().to_str().unwrap());
                let response = download(State(state.clone()), AxumPath(link),
                    "/?abi=standard".parse().unwrap()).await.unwrap();
                assert_eq!(axum::body::to_bytes(response.into_body(),128).await.unwrap().as_ref(),payload.as_bytes());
            }
            assert_eq!(state.complete_set(&source), rpc);
        }
    }

    #[tokio::test]
    async fn counts_only_explicit_empty_daily_start_reports() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let stats = state.config.cache_root.join("activity");
        let _ = update_info(State(state.clone())).await;
        assert!(!stats.exists());
        for (event, body, expected) in [
            ("unknown", "", StatusCode::BAD_REQUEST),
            ("daily-start", "unexpected", StatusCode::BAD_REQUEST),
            ("daily-start", "", StatusCode::NO_CONTENT),
        ] {
            let req = Request::post("/api/v1/update").header("x-ggfm-event",event).body(Body::from(body)).unwrap();
            assert_eq!(activity::record(State(state.clone()),req).await,expected);
        }
        let code = health(State(state.clone())).await.0.android_version.version_code;
        let req = Request::post("/api/v1/update").header("x-ggfm-event","upgrade")
            .header("x-ggfm-version",code).body(Body::empty()).unwrap();
        assert_eq!(activity::record(State(state.clone()),req).await,StatusCode::NO_CONTENT);
        let endpoint = "/api/v1/update?stats=1".parse::<axum::http::Uri>().unwrap();
        let mut headers = HeaderMap::new();
        let get = |h| activity::query(State(state.clone()),endpoint.clone(),h);
        assert_eq!(get(headers.clone()).await.status(),StatusCode::UNAUTHORIZED);
        activity::ensure_key(&state.config.cache_root).unwrap();
        headers.insert(header::AUTHORIZATION,"Bearer wrong".parse().unwrap());
        assert_eq!(get(headers.clone()).await.status(),StatusCode::UNAUTHORIZED);
        let key = fs::read_to_string(state.config.cache_root.join("stats-read.token")).unwrap();
        headers.insert(header::AUTHORIZATION,format!("Bearer {}",key.trim()).parse().unwrap());
        for suffix in ["from=2026-02-29", "from=2026-03-01&to=2026-02-28", "extra=1"] {
            let uri: axum::http::Uri = format!("{endpoint}&{suffix}").parse().unwrap();
            let query = |h| activity::query(State(state.clone()), uri.clone(), h);
            assert_eq!(query(HeaderMap::new()).await.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(query(headers.clone()).await.status(), StatusCode::BAD_REQUEST);
        }
        let response = get(headers).await;
        assert_eq!(response.status(),StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "private, no-store");
        let data = axum::body::to_bytes(response.into_body(),2048).await.unwrap();
        let report:serde_json::Value=serde_json::from_slice(&data).unwrap();
        assert_eq!(report["days"][0]["starts"],1);
        assert_eq!(report["days"][0]["upgrades"][code.to_string()],1);
    }

    #[tokio::test]
    async fn invalid_architecture_does_not_consume_grant() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let file = dir.path().join("signed.apk");
        fs::write(&file, b"signed").unwrap();
        fs::write(file.with_extension("sha256"), hex::encode(Sha256::digest(b"signed"))).unwrap();
        let Json(grant) = grant_download(&state, "A".repeat(64), file).await.unwrap();
        let redeem = |uri: &str| start_transfer(State(state.clone()),
            AxumPath(grant.download_token.clone()), uri.parse().unwrap());
        for uri in ["/?abi=standard&discord=1", "/?abi=../bad", "/?abi=armeabi-v7a", "/?abi=arm64-v8a&abi=standard"] {
            assert_eq!(redeem(uri).await.unwrap_err().0, StatusCode::BAD_REQUEST);
        }
        let Json(result) = redeem("/?abi=arm64-v8a").await.unwrap();
        let response = download(State(state), AxumPath(result["downloadToken"].as_str().unwrap().into()),
            "/".parse().unwrap()).await.unwrap();
        assert!(response.headers()[header::CONTENT_DISPOSITION].to_str().unwrap().ends_with("-arm64-v8a.apk"));
    }

    #[tokio::test]
    async fn direct_download_never_finishes_with_corrupted_or_truncated_data() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("signed.apk");
        let mut apk = vec![42; 128 * 1024 + 7];
        let length = apk.len() as u64;
        let open = || tokio::fs::File::open(&path);
        fs::write(&path, &apk).unwrap();
        assert!(checked_download(open().await.unwrap(), &path, length).await.is_err());
        fs::write(path.with_extension("sha256"), hex::encode(Sha256::digest(&apk))).unwrap();
        let body = checked_download(open().await.unwrap(), &path, length).await.unwrap();
        assert_eq!(axum::body::to_bytes(body, apk.len()).await.unwrap().as_ref(), &apk);
        apk[0] ^= 1;
        for bytes in [&apk[..], &apk[..apk.len()-1]] {
            fs::write(&path, bytes).unwrap();
            let body = checked_download(open().await.unwrap(), &path, length).await.unwrap();
            assert!(axum::body::to_bytes(body, length as usize).await.is_err());
        }
    }

    #[tokio::test]
    async fn download_filename_uses_the_serving_workers_android_version() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = test_state(dir.path());
        let revision = state.config.versions.revision + 1;
        Arc::make_mut(&mut state.config).versions.deployment_revision = Some(revision);
        let file = dir.path().join("cached.apk");
        fs::write(&file, b"test package").unwrap();
        fs::write(file.with_extension("sha256"), hex::encode(Sha256::digest(b"test package"))).unwrap();
        let Json(grant) = grant_download(&state, "cache-key".into(), file).await.unwrap();
        let Json(status) = health(State(state.clone())).await;
        let token = grant.download_token;
        let response = download(State(state.clone()), AxumPath(token.clone()), "/".parse().unwrap()).await.unwrap();
        assert_eq!(response.headers()[header::CONTENT_DISPOSITION].to_str().unwrap(),
            format!("attachment; filename=Guitar-Girl-Fan-Memorial-Build-{}.apk", status.android_version.version_code));
        assert_eq!(download(State(state), AxumPath(token), "/".parse().unwrap()).await.unwrap_err().0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn update_metadata_matches_active_deployment_and_signer() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = test_state(dir.path());
        let config = Arc::make_mut(&mut state.config);
        let revision = config.versions.revision + 1;
        config.versions.deployment_revision = Some(revision);
        config.application_id = Some("org.guitargirlresuscitation.memorial.test".into());
        config.signing.fingerprint = "AB".repeat(32);
        let Json(info) = update_info(State(state.clone())).await;
        let Json(status) = health(State(state.clone())).await;
        assert_eq!(info["schema"], 1);
        assert_eq!(info["versionCode"], status.android_version.version_code);
        assert_eq!(info["versionName"], status.android_version.version_name);
        assert_eq!(
            info["applicationId"],
            state.config.application_id.as_ref().unwrap().as_str()
        );
        assert_eq!(info["signerSha256"], state.config.signing.fingerprint);
        let versions = &state.config.versions;
        let id = PatchPlan::game_build(&versions.patch_commit, &versions.server_version);
        assert_eq!(info["gameBuild"], id);
        assert_ne!(id, PatchPlan::game_build("next", &versions.server_version));
        assert_ne!(id, PatchPlan::game_build(&versions.patch_commit, "next"));
        assert_eq!(info["androidAbi"], "arm64-v8a");
        assert_eq!(info["androidAbis"], status.android_abis);
        let extra = ggfm_patcher_core::NativeSupplement {
            source_split: "synthetic-original".into(), compatibility_manifest: "synthetic-profile".into(),
            bootstrap_so: "synthetic-bootstrap".into(), bootstrap_so_sha256: "0".repeat(64),
            dobby_so: "synthetic-dobby".into(), dobby_sha256: "0".repeat(64),
            server_so: "synthetic-server".into(), server_sha256: "0".repeat(64),
        };
        Arc::make_mut(&mut state.config).artifacts.additional_native = Some(extra);
        let Json(universal) = update_info(State(state.clone())).await;
        let Json(universal_health) = health(State(state.clone())).await;
        assert_eq!(universal["androidAbis"], serde_json::json!(["arm64-v8a", "armeabi-v7a"]));
        assert_eq!(universal["androidAbis"], universal_health.android_abis);
        assert_eq!(universal["versionCode"], info["versionCode"]);
        assert_eq!(universal["signerSha256"], info["signerSha256"]);
        Arc::make_mut(&mut state.config).artifacts.additional_native = None;
        assert_eq!(status.android_version.revision, revision);
        Arc::make_mut(&mut state.compatibility).source.abi =
            serde_json::from_value(serde_json::json!("armeabi-v7a")).unwrap();
        let Json(v7) = update_info(State(state)).await;
        assert_eq!(v7["androidAbi"], "armeabi-v7a");
        assert_eq!(v7["versionCode"], info["versionCode"]);
    }

    #[tokio::test]
    async fn absent_invalid_operator_falls_back_and_upload_is_verified_and_cleaned() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = test_state(dir.path());
        assert!(prepare_operator_source(&state).unwrap().is_none());
        let source = dir.path().join("operator-source");
        Arc::make_mut(&mut state.config).prebuilt = Some(PrebuiltConfig {
            operator_source_xapk: source.clone(),
        });
        assert!(prepare_operator_source(&state).unwrap().is_none());
        fs::write(&source, b"not a supported package").unwrap();
        assert!(prepare_operator_source(&state).unwrap().is_none());
        let Json(health) = health(State(state.clone())).await;
        assert!(!health.prebuilt_enabled);
        assert_eq!(health.heavy_worker_limit, 1);
        let request = Request::new(Body::from("incorrect source hash"));
        let error = patch_upload(State(state.clone()), HeaderMap::new(), request)
            .await
            .err()
            .unwrap();
        assert_eq!(error.0, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(state.worker.available_permits(), 1);
        assert_eq!(fs::read_dir(&state.config.work_root).unwrap().count(), 0);
        assert_eq!(fs::read_dir(&state.config.cache_root).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn prepared_proof_download_is_single_use_and_never_takes_build_permit() {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let dir = tempfile::tempdir().unwrap();
        let mut state = test_state(dir.path());
        let source = dir.path().join("synthetic-source");
        let output = dir.path().join("synthetic-result");
        let bytes: Vec<u8> = (0..256 * 1024).map(|i| (i % 251) as u8).collect();
        fs::write(&source, &bytes).unwrap();
        fs::write(&output, b"cached synthetic result").unwrap();
        fs::write(output.with_extension("sha256"), hex::encode(Sha256::digest(b"cached synthetic result"))).unwrap();
        state.prebuilt = Some(Arc::new(PreparedSource {
            source: source.clone(),
            output: output.clone(),
            cache_key: "cache-test".into(),
            source_len: bytes.len() as u64,
            source_modified: fs::metadata(source).unwrap().modified().unwrap(),
            output_len: fs::metadata(&output).unwrap().len(),
            output_modified: fs::metadata(output).unwrap().modified().unwrap(),
        }));
        let _busy = state.worker.clone().try_acquire_owned().unwrap();
        let Json(challenge) = issue_challenge(
            State(state.clone()),
            Json(ChallengeRequest {
                source_sha256: state.compatibility.source.xapk_sha256.clone(),
            }),
        )
        .await
        .unwrap();
        let proof = ChunkProof {
            nonce: challenge.nonce,
            chunks_base64: challenge
                .offsets
                .iter()
                .map(|offset| {
                    let start = *offset as usize;
                    STANDARD.encode(&bytes[start..start + challenge.chunk_size as usize])
                })
                .collect(),
        };
        let Json(ready) = prove_challenge(
            State(state.clone()),
            Json(ProofRequest {
                proof: proof.clone(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(ready.cache_key, "cache-test");
        assert!(
            prove_challenge(State(state.clone()), Json(ProofRequest { proof }))
                .await
                .is_err()
        );
        let response = download(State(state.clone()), AxumPath(ready.download_token.clone()), "/".parse().unwrap())
            .await
            .unwrap();
        assert_eq!(response.headers()[header::CONTENT_LENGTH], "23");
        assert_eq!(
            axum::body::to_bytes(response.into_body(), 1024)
                .await
                .unwrap()
                .as_ref(),
            b"cached synthetic result"
        );
        assert!(
            download(State(state.clone()), AxumPath(ready.download_token), "/".parse().unwrap())
                .await
                .is_err()
        );
        assert_eq!(state.worker.available_permits(), 0);
        let error = patch_upload(State(state), HeaderMap::new(), Request::new(Body::empty()))
            .await
            .err()
            .unwrap();
        assert_eq!(error.0, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn disconnected_request_cannot_release_a_running_worker() {
        let worker = Arc::new(Semaphore::new(1));
        let permit = worker.clone().try_acquire_owned().unwrap();
        let (release, wait) = std::sync::mpsc::channel();
        let (finished, done) = tokio::sync::oneshot::channel();
        let job = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
            drop(_permit);
            let _ = finished.send(());
        });
        drop(job); // exactly what cancellation of an awaiting HTTP future does
        assert!(worker.clone().try_acquire_owned().is_err());
        release.send(()).unwrap();
        done.await.unwrap();
        assert!(worker.try_acquire_owned().is_ok());
    }

    #[test]
    fn replaced_prepared_files_require_revalidation() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let output = dir.path().join("output");
        fs::write(&source, b"synthetic source").unwrap();
        fs::write(&output, b"synthetic output").unwrap();
        let sm = fs::metadata(&source).unwrap();
        let om = fs::metadata(&output).unwrap();
        let prepared = PreparedSource {
            source,
            output: output.clone(),
            cache_key: "test".into(),
            source_len: sm.len(),
            source_modified: sm.modified().unwrap(),
            output_len: om.len(),
            output_modified: om.modified().unwrap(),
        };
        assert!(verify_prepared_metadata(&prepared).is_ok());
        fs::write(output, b"replaced").unwrap();
        assert!(verify_prepared_metadata(&prepared).is_err());
    }
}
