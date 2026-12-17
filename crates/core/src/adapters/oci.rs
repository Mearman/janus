//! Zero-daemon OCI Registry v2 pull and whiteout-aware layer extraction
//! using host `curl`, `tar`, `zstd`, and `gzip`.

use crate::adapter::Ctx;
use crate::adapters::common;
use crate::arch::Arch;
use crate::runner::Cmd;
use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OciImageRef {
    pub registry: String,
    pub repo: String,
    pub tag: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OciLayer {
    pub digest: String,
    pub media_type: String,
    pub size: u64,
}

const ACCEPT_MANIFEST_HEADERS: &str = "Accept: application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json";

pub fn oci_arch(arch: Arch) -> &'static str {
    match arch {
        Arch::Amd64 => "amd64",
        Arch::Arm64 => "arm64",
        Arch::Armhf => "arm",
        Arch::I386 => "386",
        Arch::Riscv64 => "riscv64",
        Arch::Loongarch64 => "loong64",
    }
}

fn registry_host(registry: &str) -> &str {
    let trimmed = registry
        .trim()
        .strip_prefix("https://")
        .or_else(|| registry.trim().strip_prefix("http://"))
        .unwrap_or(registry.trim());
    trimmed.split('/').next().unwrap_or(trimmed)
}

fn valid_sha256_digest(digest: &str) -> Option<&str> {
    let hex = digest.strip_prefix("sha256:")?;
    if hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        Some(hex)
    } else {
        None
    }
}

/// Request an anonymous Bearer pull token if the registry provides `/token`.
pub fn fetch_token(ctx: &Ctx, image: &OciImageRef) -> Option<String> {
    let registry = image.registry.trim_end_matches('/');
    let host = registry_host(registry);
    let url = format!(
        "{registry}/token?service={host}&scope=repository:{}:pull",
        image.repo
    );
    let body = ctx
        .runner
        .capture(ctx.rep, &Cmd::new("curl").args(["-fsSL", &url]))
        .ok()?;
    let json: Value = serde_json::from_str(&body).ok()?;
    json.get("token")
        .or_else(|| json.get("access_token"))
        .and_then(|v| v.as_str())
        .map(String::from)
}

/// Resolve the matching platform manifest digest from an OCI index / manifest list.
pub fn parse_index_digest(doc: &Value, arch: Arch) -> Result<Option<String>> {
    let Some(manifests) = doc.get("manifests").and_then(|m| m.as_array()) else {
        return Ok(None);
    };
    let target_arch = oci_arch(arch);
    let mut fallback: Option<String> = None;
    for entry in manifests {
        let Some(platform) = entry.get("platform") else {
            continue;
        };
        let os = platform.get("os").and_then(|v| v.as_str());
        let p_arch = platform.get("architecture").and_then(|v| v.as_str());
        if os != Some("linux") || p_arch != Some(target_arch) {
            continue;
        }
        let variant = platform.get("variant").and_then(|v| v.as_str());
        let Some(digest) = entry.get("digest").and_then(|v| v.as_str()) else {
            continue;
        };
        if valid_sha256_digest(digest).is_none() {
            continue;
        }
        let preferred = match arch {
            Arch::Armhf => variant == Some("v7"),
            Arch::Arm64 => variant.is_none() || variant == Some("v8"),
            _ => variant.is_none(),
        };
        if preferred {
            return Ok(Some(digest.to_string()));
        }
        if fallback.is_none() {
            fallback = Some(digest.to_string());
        }
    }
    if let Some(d) = fallback {
        return Ok(Some(d));
    }
    bail!("OCI image index does not publish a linux/{target_arch} manifest");
}

/// Extract ordered layers from an OCI or Docker v2 manifest JSON document.
pub fn parse_manifest_layers(doc: &Value) -> Result<Vec<OciLayer>> {
    let arr = doc
        .get("layers")
        .and_then(|v| v.as_array())
        .context("OCI manifest does not contain a `layers` array")?;
    if arr.is_empty() {
        bail!("OCI manifest has zero layers");
    }
    let mut layers = Vec::with_capacity(arr.len());
    for entry in arr {
        let digest = entry
            .get("digest")
            .and_then(|v| v.as_str())
            .context("OCI layer missing `digest`")?;
        if valid_sha256_digest(digest).is_none() {
            bail!("unexpected OCI layer digest format: {digest}");
        }
        let media_type = entry
            .get("mediaType")
            .and_then(|v| v.as_str())
            .unwrap_or("application/vnd.oci.image.layer.v1.tar+gzip")
            .to_string();
        let size = entry.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
        layers.push(OciLayer {
            digest: digest.to_string(),
            media_type,
            size,
        });
    }
    Ok(layers)
}

fn fetch_json_with_token(ctx: &Ctx, url: &str, token: Option<&str>) -> Result<Value> {
    let mut cmd = Cmd::new("curl").args(["-fsSL", "-H", ACCEPT_MANIFEST_HEADERS]);
    let auth_header;
    if let Some(tok) = token {
        auth_header = format!("Authorization: Bearer {tok}");
        cmd = cmd.args(["-H", &auth_header]);
    }
    cmd = cmd.arg(url);
    let raw = ctx
        .runner
        .capture(ctx.rep, &cmd)
        .with_context(|| format!("fetching {url}"))?;
    serde_json::from_str(&raw).with_context(|| format!("parsing JSON manifest from {url}"))
}

/// Fetch and resolve the platform-specific OCI layer list for `image` and `arch`.
pub fn fetch_manifest(
    ctx: &Ctx,
    image: &OciImageRef,
    arch: Arch,
) -> Result<(Option<String>, Vec<OciLayer>)> {
    let registry = image.registry.trim_end_matches('/');
    let token = fetch_token(ctx, image);
    let manifest_url = format!("{registry}/v2/{}/manifests/{}", image.repo, image.tag);
    let doc = fetch_json_with_token(ctx, &manifest_url, token.as_deref())?;
    let manifest_doc = if let Some(digest) = parse_index_digest(&doc, arch)? {
        let digest_url = format!("{registry}/v2/{}/manifests/{digest}", image.repo);
        fetch_json_with_token(ctx, &digest_url, token.as_deref())?
    } else {
        doc
    };
    let layers = parse_manifest_layers(&manifest_doc)?;
    Ok((token, layers))
}

/// Download all `layers` into `<cache_dir>/sha256/<hex>` with SHA-256 verification.
pub fn download_layers(
    ctx: &Ctx,
    image: &OciImageRef,
    initial_token: Option<String>,
    layers: &[OciLayer],
    cache_dir: &Path,
) -> Result<Vec<PathBuf>> {
    let sha_dir = cache_dir.join("sha256");
    fs::create_dir_all(&sha_dir)?;

    let mut ordered_paths = Vec::with_capacity(layers.len());
    let mut seen_digests = HashSet::new();
    let mut unique_hexes = Vec::new();
    for layer in layers {
        let hex = valid_sha256_digest(&layer.digest)
            .with_context(|| format!("invalid layer digest {}", layer.digest))?
            .to_string();
        let blob_path = sha_dir.join(&hex);
        ordered_paths.push(blob_path);
        if seen_digests.insert(hex.clone()) {
            unique_hexes.push(hex);
        }
    }

    // Validate cached blobs concurrently, then only download missing or corrupt ones.
    let pending = Mutex::new(VecDeque::new());
    let check_queue = Mutex::new(VecDeque::from(unique_hexes));
    let check_workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(1, 4);
    std::thread::scope(|s| {
        for _ in 0..check_workers {
            s.spawn(|| loop {
                let hex = {
                    let mut q = check_queue.lock().unwrap_or_else(|e| e.into_inner());
                    q.pop_front()
                };
                let Some(hex) = hex else {
                    break;
                };
                let path = sha_dir.join(&hex);
                let cached_ok = path.is_file()
                    && common::sha256_file_hex(&path)
                        .map(|got| got == hex)
                        .unwrap_or(false);
                if !cached_ok {
                    pending
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push_back(hex);
                }
            });
        }
    });

    let queue = Mutex::new(pending.into_inner().unwrap_or_else(|e| e.into_inner()));
    let remaining = queue.lock().unwrap_or_else(|e| e.into_inner()).len();
    if remaining == 0 {
        return Ok(ordered_paths);
    }

    let registry = image.registry.trim_end_matches('/');
    let token_state = RwLock::new(initial_token);
    let token_refresh_lock = Mutex::new(());
    let failed = AtomicBool::new(false);
    let first_err: Mutex<Option<anyhow::Error>> = Mutex::new(None);
    let dl_workers = remaining.clamp(1, 8);

    std::thread::scope(|s| {
        for _ in 0..dl_workers {
            s.spawn(|| loop {
                if failed.load(Ordering::SeqCst) {
                    break;
                }
                let hex = {
                    let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
                    if failed.load(Ordering::SeqCst) {
                        None
                    } else {
                        q.pop_front()
                    }
                };
                let Some(hex) = hex else {
                    break;
                };
                let res = download_one_blob(
                    ctx,
                    registry,
                    &image.repo,
                    image,
                    &hex,
                    &sha_dir,
                    &token_state,
                    &token_refresh_lock,
                );
                if let Err(e) = res {
                    failed.store(true, Ordering::SeqCst);
                    let mut err = first_err.lock().unwrap_or_else(|e| e.into_inner());
                    if err.is_none() {
                        *err = Some(e);
                    }
                    break;
                }
            });
        }
    });

    if let Some(err) = first_err.into_inner().unwrap_or_else(|e| e.into_inner()) {
        return Err(err);
    }
    Ok(ordered_paths)
}

#[allow(clippy::too_many_arguments)]
fn download_one_blob(
    ctx: &Ctx,
    registry: &str,
    repo: &str,
    image: &OciImageRef,
    hex: &str,
    sha_dir: &Path,
    token_state: &RwLock<Option<String>>,
    token_refresh_lock: &Mutex<()>,
) -> Result<()> {
    let url = format!("{registry}/v2/{repo}/blobs/sha256:{hex}");
    static PART_SEQ: AtomicU64 = AtomicU64::new(0);
    let tmp = sha_dir.join(format!(
        "{hex}.{}.part",
        PART_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let final_path = sha_dir.join(hex);

    for attempt in 0..2 {
        let _ = fs::remove_file(&tmp);
        let tok = token_state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut cmd = Cmd::new("curl").args(["-fsSL", "--retry", "2", "--retry-delay", "2", "-o"]);
        cmd = cmd.path(&tmp);
        let auth_header;
        if let Some(t) = &tok {
            auth_header = format!("Authorization: Bearer {t}");
            cmd = cmd.args(["-H", &auth_header]);
        }
        cmd = cmd.arg(&url);

        match ctx.runner.run(ctx.rep, &cmd) {
            Ok(()) => {
                let got = common::sha256_file_hex(&tmp)?;
                if got != hex {
                    let _ = fs::remove_file(&tmp);
                    if attempt == 0 {
                        continue;
                    }
                    bail!("SHA-256 mismatch for blob {hex}: got {got}");
                }
                fs::rename(&tmp, &final_path)?;
                return Ok(());
            }
            Err(e) if attempt == 0 => {
                let _ = fs::remove_file(&tmp);
                // Tokens can expire during large multi-hundred-layer pulls; refresh once and retry.
                let _guard = token_refresh_lock.lock().unwrap_or_else(|e| e.into_inner());
                let current = token_state
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                if current == tok {
                    if let Some(fresh) = fetch_token(ctx, image) {
                        *token_state.write().unwrap_or_else(|e| e.into_inner()) = Some(fresh);
                    }
                }
                let _ = e;
            }
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                return Err(e).with_context(|| format!("downloading OCI blob sha256:{hex}"));
            }
        }
    }
    unreachable!("loop always returns on attempt 1")
}

fn decompressor_for_media_type(media_type: &str) -> Result<&'static str> {
    if media_type.ends_with("+zstd") {
        Ok("zstd -dc")
    } else if media_type.ends_with("+gzip") || media_type.ends_with(".gzip") {
        Ok("gzip -dc")
    } else if media_type == "application/vnd.oci.image.layer.v1.tar"
        || media_type == "application/vnd.docker.image.rootfs.diff.tar"
    {
        Ok("cat")
    } else {
        bail!("unsupported OCI layer media type: {media_type}");
    }
}

/// Normalize a relative tar entry path under `dest`, returning `None` if it attempts traversal.
fn safe_rel_path(entry: &str) -> Option<PathBuf> {
    let trimmed = entry.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "." {
        return None;
    }
    let mut out = PathBuf::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(part) => out.push(part),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

#[derive(Debug, PartialEq, Eq)]
enum Whiteout {
    /// Remove all pre-existing children inside `dir` (empty PathBuf means root `dest`).
    OpaqueDir(PathBuf),
    /// Remove `target` before extracting the layer.
    Delete(PathBuf),
}

fn classify_whiteouts(listing: &str) -> (Vec<Whiteout>, Vec<PathBuf>) {
    let mut ops = Vec::new();
    let mut marker_files = Vec::new();
    for line in listing.lines() {
        let Some(rel) = safe_rel_path(line) else {
            continue;
        };
        let Some(name) = rel.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let parent = rel.parent().unwrap_or_else(|| Path::new("")).to_path_buf();
        if name == ".wh..wh..opq" {
            ops.push(Whiteout::OpaqueDir(parent));
            marker_files.push(rel);
        } else if let Some(target_name) = name.strip_prefix(".wh.") {
            if !target_name.is_empty() && !target_name.contains('/') {
                ops.push(Whiteout::Delete(parent.join(target_name)));
                marker_files.push(rel);
            }
        }
    }
    (ops, marker_files)
}

fn remove_path_if_exists(p: &Path) -> Result<()> {
    match fs::symlink_metadata(p) {
        Ok(m) if m.file_type().is_dir() => fs::remove_dir_all(p)?,
        Ok(_) => fs::remove_file(p)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("inspecting {}", p.display())),
    }
    Ok(())
}

fn clear_dir_children(dir: &Path) -> Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(m) if m.file_type().is_dir() => {
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                remove_path_if_exists(&entry.path())?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn resolve_non_symlink_inside(dest: &Path, rel: &Path) -> Option<PathBuf> {
    let mut cur = dest.to_path_buf();
    let comps: Vec<_> = rel.components().collect();
    for (idx, c) in comps.iter().enumerate() {
        let Component::Normal(part) = c else {
            return None;
        };
        cur.push(part);
        // Never traverse through an earlier symlinked directory when deleting files.
        if idx + 1 < comps.len() {
            if let Ok(m) = fs::symlink_metadata(&cur) {
                if m.file_type().is_symlink() {
                    return None;
                }
            }
        }
    }
    Some(cur)
}

/// Extract ordered OCI layer blobs into `dest`, handling `.wh.*` and `.wh..wh..opq` whiteouts.
pub fn extract_layers(
    ctx: &Ctx,
    layers: &[OciLayer],
    blob_paths: &[PathBuf],
    dest: &Path,
) -> Result<()> {
    anyhow::ensure!(
        layers.len() == blob_paths.len(),
        "layer count mismatch ({} metadata vs {} blobs)",
        layers.len(),
        blob_paths.len()
    );
    fs::create_dir_all(dest)?;

    for (layer, blob) in layers.iter().zip(blob_paths.iter()) {
        let decomp = decompressor_for_media_type(&layer.media_type)?;
        let listing = ctx.runner.capture(
            ctx.rep,
            &Cmd::new("sh")
                .args(["-c", &format!("{decomp} \"$1\" | tar -tf -"), "sh"])
                .path(blob),
        )?;
        let (ops, marker_files) = classify_whiteouts(&listing);
        for op in &ops {
            match op {
                Whiteout::OpaqueDir(rel_dir) => {
                    if rel_dir.as_os_str().is_empty() {
                        clear_dir_children(dest)?;
                    } else if let Some(abs) = resolve_non_symlink_inside(dest, rel_dir) {
                        clear_dir_children(&abs)?;
                    }
                }
                Whiteout::Delete(rel_target) => {
                    if let Some(abs) = resolve_non_symlink_inside(dest, rel_target) {
                        remove_path_if_exists(&abs)?;
                    }
                }
            }
        }

        ctx.runner.run(
            ctx.rep,
            &Cmd::new("sh")
                .args([
                    "-c",
                    &format!(
                        "{decomp} \"$1\" | tar --numeric-owner --keep-directory-symlink -xf - -C \"$2\""
                    ),
                    "sh",
                ])
                .path(blob)
                .path(dest),
        )?;

        for marker in &marker_files {
            if let Some(abs) = resolve_non_symlink_inside(dest, marker) {
                let _ = remove_path_if_exists(&abs);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(target_os = "linux")]
    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("janus-oci-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parses_single_manifest_and_multiarch_index() {
        let d_amd64 = format!("sha256:{}", "a".repeat(64));
        let d_arm64 = format!("sha256:{}", "b".repeat(64));
        let index = json!({
            "manifests": [
                {
                    "digest": d_amd64,
                    "platform": { "os": "linux", "architecture": "amd64" }
                },
                {
                    "digest": d_arm64,
                    "platform": { "os": "linux", "architecture": "arm64", "variant": "v8" }
                }
            ]
        });
        assert_eq!(
            parse_index_digest(&index, Arch::Amd64).unwrap(),
            Some(d_amd64)
        );
        assert_eq!(
            parse_index_digest(&index, Arch::Arm64).unwrap(),
            Some(d_arm64)
        );
        assert!(parse_index_digest(&index, Arch::Riscv64).is_err());

        let layer_digest = format!("sha256:{}", "c".repeat(64));
        let manifest = json!({
            "layers": [
                {
                    "digest": layer_digest,
                    "mediaType": "application/vnd.oci.image.layer.v1.tar+zstd",
                    "size": 12345
                }
            ]
        });
        assert_eq!(parse_index_digest(&manifest, Arch::Amd64).unwrap(), None);
        let layers = parse_manifest_layers(&manifest).unwrap();
        assert_eq!(layers.len(), 1);
        assert_eq!(layers[0].digest, layer_digest);
        assert_eq!(layers[0].size, 12345);
    }

    #[test]
    fn classifies_oci_whiteouts_and_opaque_markers() {
        let listing = "\
./etc/normal.txt
./etc/.wh.delete-me.txt
etc/opaquedir/.wh..wh..opq
../outside/.wh.escape
/abs/.wh.root
";
        let (ops, markers) = classify_whiteouts(listing);
        assert_eq!(
            ops,
            vec![
                Whiteout::Delete(PathBuf::from("etc/delete-me.txt")),
                Whiteout::OpaqueDir(PathBuf::from("etc/opaquedir")),
            ]
        );
        assert_eq!(
            markers,
            vec![
                PathBuf::from("etc/.wh.delete-me.txt"),
                PathBuf::from("etc/opaquedir/.wh..wh..opq"),
            ]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn applies_oci_whiteouts_and_opaque_dirs_during_extraction() {
        use crate::event::NullReporter;
        use crate::runner::LocalRunner;
        use crate::spec::{BuildSpec, Output};

        let dir = temp_dir("whiteouts");
        let l1_src = dir.join("l1");
        let l2_src = dir.join("l2");
        let dest = dir.join("dest");
        fs::create_dir_all(l1_src.join("etc/keepdir")).unwrap();
        fs::create_dir_all(l1_src.join("etc/opaquedir/nested")).unwrap();
        fs::write(l1_src.join("etc/delete-me.txt"), "old\n").unwrap();
        fs::write(l1_src.join("etc/keepdir/stay.txt"), "stay\n").unwrap();
        fs::write(l1_src.join("etc/opaquedir/old.txt"), "gone\n").unwrap();
        fs::write(l1_src.join("etc/opaquedir/nested/sub.txt"), "gone2\n").unwrap();

        fs::create_dir_all(l2_src.join("etc/opaquedir")).unwrap();
        fs::write(l2_src.join("etc/.wh.delete-me.txt"), "").unwrap();
        fs::write(l2_src.join("etc/opaquedir/.wh..wh..opq"), "").unwrap();
        fs::write(l2_src.join("etc/opaquedir/fresh.txt"), "fresh\n").unwrap();

        let blob1 = dir.join("layer1.tar");
        let blob2 = dir.join("layer2.tar");
        for (src, tar_path) in [(&l1_src, &blob1), (&l2_src, &blob2)] {
            let status = std::process::Command::new("tar")
                .args(["-C"])
                .arg(src)
                .args(["-cf"])
                .arg(tar_path)
                .arg(".")
                .status()
                .unwrap();
            assert!(status.success());
        }

        let spec = BuildSpec::new(
            "bazzite",
            Output::Iso {
                path: "/tmp/x".into(),
            },
            dir.clone(),
        );
        let ctx = Ctx {
            runner: &LocalRunner::default(),
            rep: &NullReporter,
            spec: &spec,
        };
        let layers = vec![
            OciLayer {
                digest: format!("sha256:{}", "1".repeat(64)),
                media_type: "application/vnd.oci.image.layer.v1.tar".into(),
                size: 0,
            },
            OciLayer {
                digest: format!("sha256:{}", "2".repeat(64)),
                media_type: "application/vnd.oci.image.layer.v1.tar".into(),
                size: 0,
            },
        ];
        extract_layers(&ctx, &layers, &[blob1, blob2], &dest).unwrap();

        assert!(!dest.join("etc/delete-me.txt").exists());
        assert!(!dest.join("etc/.wh.delete-me.txt").exists());
        assert!(dest.join("etc/keepdir/stay.txt").is_file());
        assert!(!dest.join("etc/opaquedir/old.txt").exists());
        assert!(!dest.join("etc/opaquedir/nested").exists());
        assert!(!dest.join("etc/opaquedir/.wh..wh..opq").exists());
        assert_eq!(
            fs::read_to_string(dest.join("etc/opaquedir/fresh.txt")).unwrap(),
            "fresh\n"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
