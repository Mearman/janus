//! Orchestrates a build: prepare each architecture, then write the output.

use crate::adapter::{self, BootArtifacts, Ctx, OsAdapter, SystemTarget};
use crate::event::{Event, Reporter};
use crate::host;
use crate::metadata::{self, BuildManifest, SystemManifestEntry};
use crate::runner::Runner;
use crate::spec::{BuildSpec, Output};
use crate::target::common::SystemInput;
use crate::target::{disk, iso};
use anyhow::{bail, Context, Result};
use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::SystemTime;

/// Everything that determines a prepared system; if it changes the cached
/// rootfs is rebuilt.
fn fingerprint(
    spec: &BuildSpec,
    adapter_id: &str,
    adapter_key: &str,
    suite: &str,
    target: &SystemTarget,
) -> String {
    format!(
        "{adapter_id}|{adapter_key}|{suite}|{}|{}|{:?}|{:?}|{:?}|selftest={}|v3",
        target.variant.id,
        target.arch,
        spec.packages,
        spec.kernel_package,
        spec.mirror,
        spec.selftest
    )
}

fn prepare_system(
    ctx: &Ctx,
    adapter: &dyn OsAdapter,
    suite: &str,
    target: &SystemTarget,
    build_date: (i32, u32, u32),
) -> Result<SystemInput> {
    let spec = ctx.spec;
    let arch = target.arch;
    let variant = target.variant.id;
    let name = target.cache_name(adapter.id(), suite);
    let rootfs = spec.workdir.join("rootfs").join(&name);
    let bootdir = spec.workdir.join("boot").join(&name);
    let marker = spec.workdir.join("rootfs").join(format!("{name}.done"));
    let fp = fingerprint(spec, adapter.id(), &adapter.cache_key(), suite, target);

    let cached = fs::read_to_string(&marker)
        .map(|m| m == fp)
        .unwrap_or(false)
        && bootdir.join("vmlinuz").exists()
        && bootdir.join("initrd.img").exists();
    let boot = if cached {
        ctx.rep.emit(Event::Log {
            line: format!("reusing cached {arch} ({variant}) system"),
        });
        // The expensive base is cached; the light live configuration is
        // idempotent and re-applied so changes to it take effect.
        adapter.configure_live(ctx, arch, variant, &rootfs)?;
        BootArtifacts::from_rootfs(
            &rootfs,
            arch,
            bootdir.join("vmlinuz"),
            bootdir.join("initrd.img"),
        )?
    } else {
        let _ = fs::remove_file(&marker);
        if rootfs.exists() {
            fs::remove_dir_all(&rootfs)
                .with_context(|| format!("removing {}", rootfs.display()))?;
        }
        adapter.fetch_rootfs(ctx, arch, variant, &rootfs)?;
        adapter.configure_live(ctx, arch, variant, &rootfs)?;
        let report = adapter.sync_packages(ctx, arch, &rootfs, &spec.packages)?;
        ctx.rep.emit(Event::Log {
            line: format!(
                "{arch} ({variant}): {} packages installed, {} skipped",
                report.installed.len(),
                report.skipped.len()
            ),
        });
        let b = adapter.install_boot(ctx, arch, &rootfs, &bootdir)?;
        fs::write(&marker, &fp)?;
        b
    };
    let os_info = metadata::inspect_rootfs_os_version(&rootfs, adapter.id(), build_date);
    let kernel_version = metadata::detect_rootfs_kernel_version(&rootfs);
    Ok(SystemInput {
        target: target.clone(),
        rootfs,
        boot,
        os_info,
        kernel_version,
    })
}

fn run_parallel_ordered<T, U, F, P>(items: &[T], workers: usize, f: F, on_ok: P) -> Result<Vec<U>>
where
    T: Sync,
    U: Send,
    F: Fn(&T) -> Result<U> + Sync,
    P: Fn(&T, usize) + Sync,
{
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let worker_count = workers.min(items.len()).max(1);
    let queue = Mutex::new(items.iter().enumerate().collect::<VecDeque<_>>());
    let results: Mutex<Vec<Option<U>>> = Mutex::new((0..items.len()).map(|_| None).collect());
    let failed = AtomicBool::new(false);
    let completed = AtomicUsize::new(0);
    let first_err: Mutex<Option<anyhow::Error>> = Mutex::new(None);

    std::thread::scope(|s| {
        for _ in 0..worker_count {
            s.spawn(|| loop {
                if failed.load(Ordering::SeqCst) {
                    break;
                }
                let next = {
                    let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
                    if failed.load(Ordering::SeqCst) {
                        None
                    } else {
                        q.pop_front()
                    }
                };
                let Some((idx, item)) = next else {
                    break;
                };
                match f(item) {
                    Ok(val) => {
                        results.lock().unwrap_or_else(|e| e.into_inner())[idx] = Some(val);
                        let done = completed.fetch_add(1, Ordering::SeqCst) + 1;
                        on_ok(item, done);
                    }
                    Err(e) => {
                        failed.store(true, Ordering::SeqCst);
                        let mut err = first_err.lock().unwrap_or_else(|e| e.into_inner());
                        if err.is_none() {
                            *err = Some(e);
                        }
                        break;
                    }
                }
            });
        }
    });

    if let Some(err) = first_err.into_inner().unwrap_or_else(|e| e.into_inner()) {
        return Err(err);
    }
    Ok(results
        .into_inner()
        .unwrap_or_else(|e| e.into_inner())
        .into_iter()
        .map(|slot| slot.expect("completed parallel task stored result"))
        .collect())
}

pub fn build(runner: &dyn Runner, rep: &dyn Reporter, spec: &BuildSpec) -> Result<PathBuf> {
    spec.validate()?;
    let adapter = adapter::get(&spec.distro)?;
    let suite = spec
        .suite
        .clone()
        .unwrap_or_else(|| adapter.default_suite().to_string());
    let targets = SystemTarget::resolve_all(adapter.as_ref(), &suite, &spec.variants, &spec.archs)?;
    let ctx = Ctx { runner, rep, spec };
    let build_date = metadata::utc_date_ymd(SystemTime::now());
    let total = targets.len() + 2;
    let stage = |i: usize, name: &str| {
        rep.emit(Event::Stage {
            index: i,
            total,
            name: name.into(),
        });
    };

    stage(1, "Checking host tools");
    let mut needed: Vec<&str> = host::ISO_TOOLS.to_vec();
    needed.extend_from_slice(adapter.required_tools());
    let missing = host::missing_tools(&needed);
    if !missing.is_empty() {
        bail!("missing required tools: {}", missing.join(", "));
    }
    fs::create_dir_all(&spec.workdir)?;
    fs::create_dir_all(spec.workdir.join("rootfs"))?;
    fs::create_dir_all(spec.workdir.join("boot"))?;
    for &arch in &spec.archs {
        host::ensure_emulation(runner, rep, arch)?;
    }

    let inputs = if targets.len() == 1 {
        let t = &targets[0];
        stage(
            2,
            &format!("Preparing {} ({}) system", t.arch, t.variant.id),
        );
        vec![prepare_system(
            &ctx,
            adapter.as_ref(),
            &suite,
            t,
            build_date,
        )?]
    } else {
        let summary = targets
            .iter()
            .map(|t| {
                if t.qualified {
                    format!("{}:{}", t.variant.id, t.arch)
                } else {
                    t.arch.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        stage(
            2,
            &format!("Preparing {} systems ({summary})", targets.len()),
        );
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2)
            .min(targets.len())
            .max(1);
        let count = targets.len();
        run_parallel_ordered(
            &targets,
            workers,
            |t| {
                prepare_system(&ctx, adapter.as_ref(), &suite, t, build_date)
                    .with_context(|| format!("preparing {} ({}) system", t.arch, t.variant.id))
            },
            |t, done| {
                stage(
                    (2 + done).min(total - 1),
                    &format!("Prepared {} {} ({done}/{count})", t.variant.id, t.arch),
                );
            },
        )?
    };

    stage(targets.len() + 2, "Writing output");
    let out_path = match &spec.output {
        Output::Iso { path } => {
            iso::build(&ctx, adapter.as_ref(), &inputs, path)?;
            path.clone()
        }
        Output::Image { .. } | Output::Device { .. } => {
            disk::build(&ctx, adapter.as_ref(), &inputs)?
        }
    };

    if let Some(manifest_path) = &spec.manifest {
        if let Some(parent) = manifest_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut variants = Vec::new();
        for inp in &inputs {
            let v = inp.target.variant.id.to_string();
            if !variants.contains(&v) {
                variants.push(v);
            }
        }
        let os_version = inputs
            .first()
            .map(|i| i.os_info.clone())
            .unwrap_or_else(|| {
                metadata::os_version_from_fields(
                    &std::collections::BTreeMap::new(),
                    None,
                    adapter.id(),
                    build_date,
                )
            });
        let manifest = BuildManifest {
            janus_version: env!("CARGO_PKG_VERSION").to_string(),
            distro: adapter.id().to_string(),
            suite,
            variants,
            archs: spec.archs.clone(),
            persistence: spec.persistence,
            output: out_path.display().to_string(),
            output_size_bytes: fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0),
            build_date: metadata::format_date_iso(build_date),
            os_version,
            systems: inputs
                .iter()
                .map(|inp| SystemManifestEntry {
                    variant: inp.target.variant.id.to_string(),
                    variant_label: inp.target.variant.label.to_string(),
                    arch: inp.target.arch,
                    media_dir: inp.target.media_dir(),
                    pretty_name: inp.os_info.pretty_name.clone(),
                    version_id: inp.os_info.version_id.clone(),
                    kernel_version: inp.kernel_version.clone(),
                })
                .collect(),
        };
        let json = serde_json::to_string_pretty(&manifest)?;
        fs::write(manifest_path, json)?;
    }

    rep.emit(Event::Done {
        output: out_path.display().to_string(),
    });
    Ok(out_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn parallel_ordered_preserves_input_order() {
        let items = [40_u64, 10, 30, 5];
        let out = run_parallel_ordered(
            &items,
            4,
            |&ms| {
                std::thread::sleep(Duration::from_millis(ms));
                Ok(ms * 2)
            },
            |_, _| {},
        )
        .unwrap();
        assert_eq!(out, vec![80, 20, 60, 10]);
    }

    #[test]
    fn parallel_ordered_stops_queued_work_on_first_error() {
        let items = [1_usize, 2, 3, 4, 5, 6];
        let ran = AtomicUsize::new(0);
        let err = run_parallel_ordered(
            &items,
            1,
            |&x| {
                ran.fetch_add(1, Ordering::SeqCst);
                if x == 2 {
                    bail!("boom-{x}");
                }
                Ok(x)
            },
            |_, _| {},
        )
        .unwrap_err();
        assert!(err.to_string().contains("boom-2"));
        assert_eq!(ran.load(Ordering::SeqCst), 2);
    }
}
