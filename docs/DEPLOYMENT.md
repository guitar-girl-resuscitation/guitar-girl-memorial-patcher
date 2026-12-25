# Deployment and release contract

Public deployments also require the configuration and verification checklist
in [PUBLIC_DEPLOYMENT.md](PUBLIC_DEPLOYMENT.md). The example now assumes a local
Cloudflare Tunnel connector and `https://patch.example.org`; replace that origin. For
loopback-only development, omit `security` to use the safe direct-peer defaults.

## Patch reference

The release checkout must expose the Patch repository at `patch/` and pin a
full Git commit. Clone the release with:

```text
git clone --recurse-submodules https://github.com/guitar-girl-resuscitation/guitar-girl-memorial-patcher
cd guitar-girl-memorial-patcher
git submodule update --init --checkout
```

Production configuration must match that exact clean Patch checkout and never
use the all-zero development sentinel. Download Server and Patch artifacts as a
matched pair: the native Patch is built against the Server SHA and both embed
the same policy fingerprint. The runtime library is shipped as `libggfm_server.so`.

## Modes

### Full upload

The browser checks the file hash and uploads up to 768 MiB. The server verifies
the entire XAPK on each request, then checks for a matching cached APK before
running a build. The temporary upload and intermediates are removed when the worker
finishes, even if the browser disconnected. Exactly one heavy worker may run;
new uploads receive HTTP 503 while it is busy. Uploads time out after ten
minutes total or thirty seconds without a chunk.

### Verified Patch Cache

This optional patch cache uses a proof-of-possession check. Keep the original
XAPK outside the repository. At startup the worker validates it and builds or
verifies the matching signed APK in private storage. A missing or invalid
original selects full upload. The page reads `/healthz` to choose the flow.

Each visitor selects their own original. After a local hash check, the browser
answers a single-use challenge with eight random 64 KiB ranges. The server
checks those bytes before granting a one-use token. The page exchanges it for
a retryable ten-minute link to the cached APK. The worker can serve a cache hit without
receiving the full XAPK or running the build pipeline for that visitor. The APK download still transfers the full file.

Existing integrations keep the configuration key `prebuilt.operatorSourceXapk`,
the health field `prebuiltEnabled` and the `/api/v1/prebuilt/` routes.

Do not expose cache, work, source or signing directories through a static web
server. Cached APKs contain game resources and must never become Release
assets or Git files. Operators remain responsible for distribution rights.
A successful challenge only checks file possession.

Original files and cached APKs are immutable while running.
Replacing them requires restarting the patcher for full validation. Per-user
proof reads only challenged ranges, never rebuilds or hashes the entire output.
The cache identity includes the source SHA, exact Patch commit, Server SHA/ABI,
policy and bootstrap hashes, application ID, signer fingerprint, APK epoch,
compatibility manifest and apktool. Persist `cacheRoot/apk-cache/` across updates. Changing a moving
Nightly label cannot accidentally reuse an older build.

## Limits and secrets

## Starting a deployment

1. Keep the `patch/` checkout at its pinned commit. Obtain its compiled runtime
   archive and read `dependencies.json` for the exact Server artifact/commit.
   Verify SHA-256 values; do not mix independently downloaded moving Nightlies.
2. Install Java 21, Android SDK platform/build-tools 35.0.0, a compatible apktool
   JAR, and Python 3.11. Install `patch/tools/requirements.lock.txt` into a private
   Python environment; no game resources are installed by these requirements.
3. Copy `config/patcher.example.json` outside the repository and replace every
   placeholder. Set absolute tool/runtime paths, the exact Patch commit, the
   matching hashes, the signing certificate fingerprint and an application-ID
   suffix for self-hosted signing. Keep the keystore outside the web root.
4. Set `GGFM_PATCHER_CONFIG` to that configuration and the two password
   environment variables named by it. Set `RUST_LOG=info` for diagnostic logs,
   then run `ggfm-patcher-web`. A bad dependency fails before the port opens.
5. Place an optional verified original at `prebuilt.operatorSourceXapk` and
   restart. Otherwise omit `prebuilt` or leave that path absent. Neither the
   source nor a prepatched APK is supplied by this project.

The service listens only on loopback. Public ingress is Cloudflare Tunnel only;
follow PUBLIC_DEPLOYMENT.md for cache rules, visitor identity and the important
Cloudflare full-upload size/timeout restrictions. Use a dedicated nonprivileged worker account
and a filesystem/container disk quota. Cache and temporary directories are
private; manage old deployment caches explicitly, never expose them as static
downloads. One process per deployment is required for the single-worker limit.

## Upstream updates

Android build numbering is automatic in compiled releases. Omit
`versions.revision` (remove the former fixed `1`) and let the embedded workflow
revision select the output version. Conflicting values fail before serving.
Preserve your application ID and keystore across updates. See
[VERSIONING.md](VERSIONING.md) for release/re-run semantics and local builds.

`Update verified Patch release` checks every six hours and can be run manually.
It accepts only a published Patch runtime whose digest and source commit match
the upstream Release, updates the gitlink and `config/upstream-patch.json`, runs
tests/content guards, then commits only those two pins. A pin-only bot push
does not rebuild the unchanged Patcher: running deployments fetch the new
verified Patch runtime independently. A failed check cannot update main.

That workflow updates source references. The independent Linux deployment
supervisor also updates running deployments; these are separate mechanisms.
No APK is ever uploaded to GitHub by either workflow.

### Managed Linux / Docker runtime

Docker starts the stable `run_managed.py` supervisor automatically. For a native
deployment, install that authored script once alongside the seeded binaries:

```sh
python3.11 /opt/ggfm/patcher/deploy/run_managed.py \
  --config /srv/ggfm/patcher.json \
  --binary /opt/ggfm/patcher/ggfm-patcher-web \
  --state /srv/ggfm/updates
```

Use the same private signing-password environment as the ordinary worker. Run
as a dedicated unprivileged Linux user; the state directory must be writable
only by that user. The included systemd unit supervises this entry point.
Keep configuration, source XAPK, signing directory, cache **and update state**
on persistent storage. Docker uses `/data/updates`; never recreate `/data` when
updating. Set Docker `--stop-timeout 3600` so an active patch job can drain.

The supervisor checks GitHub at startup and every five minutes. It verifies immutable asset
IDs, GitHub SHA-256, every archive member, exact source commits and Server/policy
pairing. Patch-only changes reuse the worker; worker-only changes reuse the
runtime. Native libraries are downloaded precompiled, never rebuilt per user.
Source transformation scripts use a clean, commit-specific Patch checkout.
A changed Python lock gets its own private environment. Java, Android tools,
Python and OS dependencies remain the base deployment's responsibility: an
incompatible worker API is rejected rather than silently upgrading the OS.

Each candidate reserves a new deployment generation. Web-only deployments
keep the previous signed APK version and verify the cached set before serving.
With the [stable ingress](BLUE_GREEN.md), the old worker keeps serving while the
candidate warms the optional patch cache under a shared OS build lock.
After 30 seconds of stable health, new traffic switches; old challenges, tokens
and streams still reach the old worker until drained. Failure leaves the old
worker online; failed revisions are not reused. Legacy entries without a gateway
still have a maintenance window: install the incremental gateway overlay once.
A change of package ID, signer or origin is rejected on restart.
There is a maintenance interval during rebuild, not zero-downtime service.
The immutable generation configuration and last active pair survive restart.

To pause checks, set `GGFM_AUTO_UPDATE=0` (Docker or native), or use
`--no-updates`. The active generation still runs. No update deletes the old
signing key, original source or saves. The supervisor checks retention hourly,
including when update polling is disabled. It waits for the retired worker to
drain and keeps the active and recorded rollback generations, shared runtimes
and bootstrap inputs. It removes obsolete managed artifacts, source checkouts,
virtual environments, generation configs and same-deployment cached XAPKs after
observing them unused for at least 24 hours. Initial observation is a grace
period even for older installations. Keep the cache and update directories
dedicated to this deployment. Reserve space for a new build during the grace
period. Existing native installations need the updated `worker/deploy/run_managed.py`
and one supervisor restart. Docker installations need the updated supervisor
in their image or a bind mount over `/opt/ggfm/docker/run_managed.py`.

`/api/v1/update` advertises only the running generation's version, application
ID and signer. Packages embed this deployment's validated HTTPS origin. The
client offers a browser link back to it, never silently downloads/installs or
uploads saves. A deployment version is allocated per generation, not per user
download or restart. Keep `versions.revision` unset in numbered releases;
`versions.deploymentRevision` is owned by the managed supervisor.

### 自动更新（中文）

Docker 默认使用独立入口自动检查 Patcher 与 Patch 的 GitHub 发布。
仅 Patch 更新时直接复用已编译 worker；仅 Patcher 更新时复用运行时。
新版先校验哈希与版本，通过跨进程构建锁在后台预热补丁缓存，连续健康 30 秒后切流，
旧下载和令牌保留到排空；失败继续服务旧版。旧部署需要先安装一次常驻入口
增量包；未装入口仍有维护窗口。详见 [持续服务更新](BLUE_GREEN.md)。每次有效候选分配持久化的递增
版本号，不随访客下载或进程重启增加，失败版本号也不复用。

原包、签名密钥、配置、缓存及 `/data/updates` 必须持久化，不能升级时清空。
用 `GGFM_AUTO_UPDATE=0` 可暂停更新。新版常驻入口每小时检查一次，等旧下载排空，
保留当前版、回滚版及它们使用的文件。其他托管产物首次确认闲置满 24 小时后自动回收，
包括历史纪念版 XAPK 和已无引用的分块密钥。首次启用也有同样的宽限期。
旧版宝塔部署需覆盖 `worker/deploy/run_managed.py` 并重启一次 Patcher 进程；
容器部署需更新入口脚本或挂载到 `/opt/ggfm/docker/run_managed.py`。之后无需定期手动清理。
请使用独立缓存目录，给构建和宽限期留足磁盘空间。
游戏内更新提示只返回产出此包的站点，不自动安装，也不会上传玩家存档。

## Optional Discord Rich Presence

The default APK includes no Discord SDK. An operator with access to the
Discord Social SDK can prepare a private bundle once on a development machine.
Use version 1.11.25943, Python 3.11, a JDK, Android platform 35, build tools
35.0.0 and NDK 27.3.13750724. Keep the input, output and configuration outside
the checkout and outside the web root. Review the [Discord SDK terms](https://support-dev.discord.com/hc/en-us/articles/30225844245271-Discord-Social-SDK-Terms)
before enabling this integration.

```sh
python3.11 tools/prepare_discord.py "$SDK_ARCHIVE" /srv/ggfm/private/discord-sdk \
  --android-sdk "$ANDROID_HOME" > /srv/ggfm/private/discord.json
```

For managed deployments, place `discord.json` next to `patcher.json`. Set
`discord.applicationId` to your public **decimal string** and optionally
`discord.largeImage` to an uploaded asset key or `cdn_<asset-id>`. For Android,
prefer the latter with the numeric ID of an asset uploaded to the same app.
The v2 bridge builds the Discord CDN URL locally and sets the game name explicitly.
Existing key-based configurations still work. To upgrade from v1, prepare a
new private directory with the updated bridge, then switch the descriptor
to the new files and hashes. A worker update alone keeps the existing bridge.
Set `discord.directory` to
`discord-sdk` when copying the directory between machines. Never enter a bot
token or client secret. Keep the generated hashes. Upgrade the supervisor and
restart it once. It includes the private settings when staging the next
generation and verifies the files before enabling the option. Remove the
descriptor and restart to disable the option for future builds. Keep old
SDK directories until workers using them have drained.

Standalone workers accept the same top-level `discord` object in the worker
config with an absolute directory. Allocate a new deployment revision when
changing APK inputs. For a local standalone APK use `patch --discord-config
/srv/ggfm/private/discord.json` with an absolute directory and the usual
arguments. Use a matching Patch release with presence support.

Budget for two signed APK sets per retained revision. Standard and Discord
builds use the same signing identity and Android version. The optional build
includes the SDK, the application ID, its asset key and license notices. It
does not add microphone permissions or a voice service. The website defaults
to the standard APK. The RPC edition defaults to sharing and preserves explicit
launcher preferences across updates. Players can turn off sharing of their
chapter, Lily level, track or stage and elapsed time with Discord on the device.

## Quotas

- archive entries: 64
- expanded XAPK: 1.5 GiB
- request workspace: 6 GiB
- each external tool: 15 minutes
- heavy workers: 1

Keystore passwords are read only from configured environment variables. The
official signing key belongs in deployment secrets or an HSM. A self-hosted
deployment without that key must use an application-id suffix and its own
certificate.

## Device smoke test

The patch pipeline itself is deterministic and never silently selects a phone.
Installation is an explicit release-gate action requiring a serial:

```text
python tools/smoke-test-android.py output.apk --serial emulator-5554
```

The script installs one APK, verifies the memorial package path,
launches it, and checks that the process remains alive. It does not uninstall
the official game or erase application data.

## Daily starts and updates / 启动与更新统计

The launcher uses two independent switches under About. Automatic update checks
and launch/update statistics default to on. A GET on `/api/v1/update` never
counts a launch. Only explicit empty POSTs count. The launcher records a daily
Start locally after a successful response, and attempts to report the installed
version on the first open after an upgrade. There is no background retry or
persistent device ID. The network and reverse proxies still see normal request
metadata. Exclude authorization headers from logs and bypass caching on /api/.

On the Patcher host, read the private `cacheRoot` in the deployment config. The
worker generates `stats-read.token` there on first start. Keep it outside the web
root. To rotate it, atomically replace it with a private file containing a random
32-byte secret encoded as 64 hex characters. Never put it in a URL or APK.

```sh
# Set CACHE_ROOT and ORIGIN to your private cache path and HTTPS site.
printf 'Authorization: Bearer %s\n' "$(cat "$CACHE_ROOT/stats-read.token")" |
  curl --fail --silent --show-error --header @- "$ORIGIN/api/v1/update?stats=1"
```

Visit `/admin` over HTTPS and paste the read-only key into the login form.
For older managed gateways use `/#admin` (opens `/?ggfm-admin=1`). The page
keeps the key in memory until logout or navigation. It opens on the last 30 UTC
dates. Use All history or select an inclusive date range. Keep the private
`cacheRoot/activity/` directory on persistent storage and include it in backups.
Daily aggregates have no automatic expiry. The API accepts `from` and `to` as
YYYY-MM-DD and returns up to 366 recorded days newest first. For the next page
pass `nextTo` as `to`. Missing days have no recorded reports. Each day contains
first and last UTC receipt times and hourly totals for starts and each upgrade
version. No individual event history is kept. Counts are best effort. Offline devices, opt-outs,
missed responses, reinstalls and fabricated requests can affect the totals.
The public write path is rate limited but does not identify or authenticate players.

启动器「关于」里有两个独立开关，默认开启。点击启动后，每份安装每天成功上报一次。
更新后首次打开时另报新版本号，首次安装不计更新。统计不收集设备标识、游戏时长或存档。
普通检查更新不会计入统计。代理仍可能记录 IP 等访问信息。

用 HTTPS 打开 `/admin`，旧网关使用 `/#admin`（跳转到 `/?ggfm-admin=1`）。
首次启动新版服务后，将私有 `cacheRoot/stats-read.token` 的内容填入登录框。
密钥仅存在当前页面内存中，退出或刷新后需重新输入。请勿放入网址、安装包或公开目录。
默认显示近 30 天，可查全部历史或按日期筛选。请持久化并备份 `cacheRoot/activity/`。
每日汇总长期保留，按服务器收到请求的 UTC 时间记录首次、末次和每小时次数，不保存个人轨迹。
接口支持 `from`、`to`（YYYY-MM-DD，含首尾），每页最多 366 个有数据的日期，倒序排列。
用返回的 `nextTo` 作为下一页的 `to`，直到其为 null。
`starts` 是启动上报数，`upgrades` 按新版本号列出更新后首次打开的上报数。
这两个指标只适合观察趋势。离线、关闭统计、重装或伪造请求都会影响结果。
