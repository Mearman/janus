//! Orchestrates a build: prepare each architecture, then write the output.

use crate::adapter::{self, BootArtifacts, Ctx};
use crate::arch::Arch;
use crate::event::{Event, Reporter};
use crate::host;
use crate::runner::Runner;
use crate::spec::{BuildSpec, Output};
use crate::target::common::ArchInput;
use crate::target::{disk, iso};
use anyhow::{bail, Context, Result};
use std::fs;
use std::path::PathBuf;

/// Everything that determines a prepared system; if it changes the cached
/// rootfs is rebuilt.
fn fingerprint(
    spec: &BuildSpec,
    adapter_id: &str,
    adapter_key: &str,
    suite: &str,
    arch: Arch,
) -> String {
    format!(
        "{adapter_id}|{adapter_key}|{suite}|{arch}|{:?}|{:?}|{:?}|selftest={}|v1",
        spec.packages, spec.kernel_package, spec.mirror, spec.selftest
    )
}

pub fn build(runner: &dyn Runner, rep: &dyn Reporter, spec: &BuildSpec) -> Result<PathBuf> {
    spec.validate()?;
    let adapter = adapter::get(&spec.distro)?;
    let suite = spec
        .suite
        .clone()
        .unwrap_or_else(|| adapter.default_suite().to_string());
    for &arch in &spec.archs {
        adapter.supports(&suite, arch)?;
    }
    let ctx = Ctx { runner, rep, spec };
    let total = spec.archs.len() + 2;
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

    let mut inputs = Vec::new();
    for (n, &arch) in spec.archs.iter().enumerate() {
        stage(2 + n, &format!("Preparing {arch} system"));
        let name = format!("{}-{suite}-{arch}", adapter.id());
        let rootfs = spec.workdir.join("rootfs").join(&name);
        let bootdir = spec.workdir.join("boot").join(&name);
        let marker = spec.workdir.join("rootfs").join(format!("{name}.done"));
        let fp = fingerprint(spec, adapter.id(), &adapter.cache_key(), &suite, arch);

        let cached = fs::read_to_string(&marker)
            .map(|m| m == fp)
            .unwrap_or(false)
            && bootdir.join("vmlinuz").exists()
            && bootdir.join("initrd.img").exists();
        let boot = if cached {
            rep.emit(Event::Log {
                line: format!("reusing cached {arch} system"),
            });
            // The expensive base is cached; the light live configuration is
            // idempotent and re-applied so changes to it take effect.
            adapter.configure_live(&ctx, arch, &rootfs)?;
            let modules = rootfs.join("usr/lib/grub").join(arch.grub_platform());
            BootArtifacts {
                kernel: bootdir.join("vmlinuz"),
                initrd: bootdir.join("initrd.img"),
                grub_modules: modules,
            }
        } else {
            let _ = fs::remove_file(&marker);
            if rootfs.exists() {
                fs::remove_dir_all(&rootfs)
                    .with_context(|| format!("removing {}", rootfs.display()))?;
            }
            adapter.fetch_rootfs(&ctx, arch, &rootfs)?;
            adapter.configure_live(&ctx, arch, &rootfs)?;
            let report = adapter.sync_packages(&ctx, arch, &rootfs, &spec.packages)?;
            rep.emit(Event::Log {
                line: format!(
                    "{arch}: {} packages installed, {} skipped",
                    report.installed.len(),
                    report.skipped.len()
                ),
            });
            let b = adapter.install_boot(&ctx, arch, &rootfs, &bootdir)?;
            fs::write(&marker, &fp)?;
            b
        };
        inputs.push(ArchInput { arch, rootfs, boot });
    }

    stage(spec.archs.len() + 2, "Writing output");
    match &spec.output {
        Output::Iso { path } => {
            iso::build(&ctx, adapter.as_ref(), &inputs, path)?;
            rep.emit(Event::Done {
                output: path.display().to_string(),
            });
            Ok(path.clone())
        }
        Output::Image { .. } | Output::Device { .. } => {
            let dest = disk::build(&ctx, adapter.as_ref(), &inputs)?;
            rep.emit(Event::Done {
                output: dest.display().to_string(),
            });
            Ok(dest)
        }
    }
}
