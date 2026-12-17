use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand};
use janus_core::adapter::{self, Ctx};
use janus_core::event::{Event, Reporter};
use janus_core::qemu::{self, BootTest};
use janus_core::runner::LocalRunner;
use janus_core::{host, persist, Arch, BuildSpec, Output, Persistence};
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

#[derive(Parser)]
#[command(
    name = "janus",
    version,
    about = "Build multi-architecture bootable Linux media"
)]
struct Cli {
    /// Print every command and its output (always written to the log file).
    #[arg(short, long, global = true)]
    verbose: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Build a bootable medium.
    Build(Box<BuildArgs>),
    /// Boot a medium under QEMU and check the serial console for markers.
    TestBoot(TestBootArgs),
    /// Create persistence volume images for a persistence mode.
    Persist(PersistArgs),
    /// Add persistence partitions after a hybrid ISO written to a drive or file.
    PersistAdd(PersistAddArgs),
    /// Check that the host has what building needs.
    Doctor(DoctorArgs),
    /// List supported distributions.
    Adapters,
}

#[derive(Args)]
struct DoctorArgs {
    /// Check tools for a single distribution only.
    #[arg(long)]
    distro: Option<String>,
}

#[derive(Args)]
struct BuildArgs {
    #[arg(long, default_value = "ubuntu")]
    distro: String,
    #[arg(long)]
    suite: Option<String>,
    /// Architectures, comma separated (amd64,arm64).
    #[arg(long, value_delimiter = ',', default_value = "amd64,arm64")]
    arch: Vec<Arch>,
    /// OS variants to include (adapter default if omitted; repeatable or comma-separated).
    #[arg(long, value_delimiter = ',')]
    variant: Vec<String>,
    /// Write a hybrid ISO to this path.
    #[arg(long, conflicts_with_all = ["image", "device"])]
    iso: Option<PathBuf>,
    /// Write a raw GPT disk image to this path (see --size-mib).
    #[arg(long, conflicts_with = "device")]
    image: Option<PathBuf>,
    /// Image size in MiB (default 2048).
    #[arg(long, default_value_t = 2048)]
    size_mib: u64,
    /// Write directly to this block device. ERASES THE DEVICE; requires --yes-erase.
    #[arg(long)]
    device: Option<PathBuf>,
    /// Confirm erasing the device: repeat its path exactly.
    #[arg(long, value_name = "DEVICE")]
    yes_erase: Option<PathBuf>,
    /// Size of each persistence partition on disk outputs, in MiB.
    #[arg(long)]
    data_size_mib: Option<u64>,
    #[arg(long, default_value = "none")]
    persistence: Persistence,
    /// A package to install on every architecture (repeatable).
    #[arg(long = "package", short = 'p')]
    packages: Vec<String>,
    /// File with one package name per line.
    #[arg(long)]
    packages_file: Option<PathBuf>,
    #[arg(long, default_value = "./janus-work")]
    workdir: PathBuf,
    #[arg(long)]
    kernel_package: Option<String>,
    #[arg(long)]
    mirror: Option<String>,
    /// Write a JSON build manifest describing OS version, variants, and built targets.
    #[arg(long)]
    manifest: Option<PathBuf>,
    /// Add boot-time self-test markers (for automated testing).
    #[arg(long)]
    selftest: bool,
    #[arg(long, default_value = "JANUS_LIVE")]
    label: String,
    /// Run the privileged build through this helper binary instead of in-process.
    #[arg(long, value_name = "PATH")]
    helper: Option<PathBuf>,
    /// With --helper: start it through pkexec (polkit) so this process need not be root.
    #[arg(long, requires = "helper")]
    pkexec: bool,
}

fn parse_sector_size(s: &str) -> Result<u32, String> {
    match s {
        "512" => Ok(512),
        "4096" => Ok(4096),
        _ => Err("expected 512 or 4096".into()),
    }
}

#[derive(Args)]
struct TestBootArgs {
    #[arg(long)]
    iso: Option<PathBuf>,
    #[arg(long)]
    arch: Arch,
    /// Extra raw disk (e.g. a persistence volume); repeatable.
    #[arg(long = "disk")]
    disks: Vec<PathBuf>,
    /// Block size the raw disks present to the guest, to emulate a 4096-byte-sector (4Kn) drive.
    #[arg(long, default_value_t = 512, value_parser = parse_sector_size)]
    sector_size: u32,
    /// Boot through legacy BIOS (SeaBIOS) instead of UEFI; amd64 and i386 only.
    #[arg(long)]
    bios: bool,
    /// 0-based GRUB menu entry index to select over the serial console.
    #[arg(long, default_value_t = 0)]
    menu_entry: usize,
    /// String that must appear on the serial console; repeatable.
    #[arg(long = "expect", default_value = "JANUS-DONE")]
    expect: Vec<String>,
    #[arg(long, default_value_t = 900)]
    timeout: u64,
    #[arg(long, default_value_t = 2048)]
    memory: u32,
    #[arg(long, default_value = "./janus-work/qemu")]
    workdir: PathBuf,
    /// Write the full console log here.
    #[arg(long)]
    log: Option<PathBuf>,
}

#[derive(Args)]
struct PersistArgs {
    #[arg(long, default_value = "ubuntu")]
    distro: String,
    #[arg(long, default_value = "data-only")]
    persistence: Persistence,
    #[arg(long, value_delimiter = ',', default_value = "amd64,arm64")]
    arch: Vec<Arch>,
    /// OS variants to create per-variant persistence volumes for (adapter default if omitted).
    #[arg(long, value_delimiter = ',')]
    variant: Vec<String>,
    #[arg(long, default_value_t = 64)]
    size_mib: u64,
    #[arg(long)]
    out_dir: PathBuf,
}

#[derive(Args)]
struct PersistAddArgs {
    /// Block device (or image file) that holds a hybrid ISO.
    #[arg(long)]
    target: PathBuf,
    #[arg(long, default_value = "ubuntu")]
    distro: String,
    #[arg(long, default_value = "data-only")]
    persistence: Persistence,
    #[arg(long, value_delimiter = ',', default_value = "amd64,arm64")]
    arch: Vec<Arch>,
    /// OS variants to create per-variant persistence volumes for (adapter default if omitted).
    #[arg(long, value_delimiter = ',')]
    variant: Vec<String>,
    /// Size of each per-architecture volume in MiB.
    #[arg(long)]
    data_size_mib: Option<u64>,
    /// For an image file: extend it to this size first.
    #[arg(long)]
    grow_to_mib: Option<u64>,
    /// Required for block devices: repeat the device path.
    #[arg(long, value_name = "DEVICE")]
    yes_modify: Option<PathBuf>,
    #[arg(long, default_value = "./janus-work")]
    workdir: PathBuf,
}

struct CliReporter {
    verbose: bool,
    log: Mutex<Option<File>>,
}

impl Reporter for CliReporter {
    fn emit(&self, event: Event) {
        if let Some(f) = self.log.lock().unwrap().as_mut() {
            let _ = writeln!(f, "{}", serde_json::to_string(&event).unwrap_or_default());
        }
        match event {
            Event::Stage { index, total, name } => eprintln!("[{index}/{total}] {name}"),
            Event::Warning { message } => eprintln!("warning: {message}"),
            Event::Done { output } => eprintln!("done: {output}"),
            Event::Log { line } => {
                if self.verbose {
                    eprintln!("  {line}");
                }
            }
        }
    }
}

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Adapters => {
            for id in janus_core::adapters::ids() {
                let a = janus_core::adapters::get(id)?;
                let def = a.default_variant();
                let variants = a
                    .variants()
                    .iter()
                    .map(|v| {
                        if v.id == def {
                            format!("{} [default]", v.id)
                        } else {
                            v.id.to_string()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                println!(
                    "{id}\t(default suite: {}; variants: {variants})",
                    a.default_suite()
                );
            }
            Ok(())
        }
        Cmd::Doctor(a) => doctor(a),
        Cmd::Build(a) => build(cli.verbose, *a),
        Cmd::TestBoot(a) => test_boot(cli.verbose, a),
        Cmd::Persist(a) => persist_cmd(cli.verbose, a),
        Cmd::PersistAdd(a) => persist_add(cli.verbose, a),
    }
}

fn reporter(verbose: bool, log: Option<PathBuf>) -> Result<CliReporter> {
    let file = match log {
        Some(p) => {
            if let Some(d) = p.parent() {
                std::fs::create_dir_all(d)?;
            }
            Some(File::create(&p).with_context(|| format!("creating {}", p.display()))?)
        }
        None => None,
    };
    Ok(CliReporter {
        verbose,
        log: Mutex::new(file),
    })
}

struct DoctorAdapter {
    id: String,
    tools: Vec<(String, bool)>,
    ready: bool,
}

struct DoctorReport {
    common: Vec<(String, bool)>,
    adapters: Vec<DoctorAdapter>,
    missing_common: bool,
    usable_adapters: usize,
}

impl DoctorReport {
    fn ensure_ok(&self, distro: Option<&str>) -> Result<()> {
        if self.missing_common {
            bail!("some required tools are missing");
        }
        if let Some(id) = distro {
            if self.usable_adapters == 0 {
                bail!("missing required tools for {id}");
            }
        } else if self.usable_adapters == 0 {
            bail!("no distribution adapters have all required host tools");
        }
        Ok(())
    }
}

fn doctor_check(distro: Option<&str>, has_tool: impl Fn(&str) -> bool) -> Result<DoctorReport> {
    if let Some(id) = distro {
        janus_core::adapters::get(id)?;
    }
    let common: Vec<(String, bool)> = host::ISO_TOOLS
        .iter()
        .map(|&t| (t.to_string(), has_tool(t)))
        .collect();
    let missing_common = common.iter().any(|(_, ok)| !ok);
    let ids: Vec<&str> = match distro {
        Some(id) => vec![id],
        None => janus_core::adapters::ids().to_vec(),
    };
    let mut adapters = Vec::with_capacity(ids.len());
    for id in ids {
        let a = janus_core::adapters::get(id)?;
        let tools: Vec<(String, bool)> = a
            .required_tools()
            .iter()
            .map(|&t| (t.to_string(), has_tool(t)))
            .collect();
        let ready = tools.iter().all(|(_, ok)| *ok);
        adapters.push(DoctorAdapter {
            id: id.to_string(),
            tools,
            ready,
        });
    }
    let usable_adapters = adapters.iter().filter(|a| a.ready).count();
    Ok(DoctorReport {
        common,
        adapters,
        missing_common,
        usable_adapters,
    })
}

fn doctor(args: DoctorArgs) -> Result<()> {
    let report = doctor_check(args.distro.as_deref(), host::which)?;
    println!("common tools:");
    for (t, ok) in &report.common {
        println!("{} {t}", if *ok { "ok     " } else { "MISSING" });
    }
    for a in &report.adapters {
        let status = if a.ready { "ready" } else { "unavailable" };
        println!("distro {} ({status}):", a.id);
        for (t, ok) in &a.tools {
            println!(
                "{} {t}  (for {})",
                if *ok { "ok     " } else { "MISSING" },
                a.id
            );
        }
    }
    for arch in Arch::ALL {
        match qemu::firmware(arch) {
            Ok((c, _)) => println!("ok      UEFI firmware for {arch}: {}", c.display()),
            Err(_) => println!("missing UEFI firmware for {arch} (only needed for test-boot)"),
        }
    }
    match host::host_arch() {
        Some(h) => println!("host architecture: {h}"),
        None => println!(
            "host architecture: unsupported ({})",
            std::env::consts::ARCH
        ),
    }
    report.ensure_ok(args.distro.as_deref())
}

fn build(verbose: bool, a: BuildArgs) -> Result<()> {
    let output = match (a.iso, a.image, a.device) {
        (Some(path), None, None) => Output::Iso { path },
        (None, Some(path), None) => Output::Image {
            path,
            size_mib: a.size_mib,
        },
        (None, None, Some(path)) => Output::Device { path },
        _ => bail!("choose exactly one output: --iso <path>, --image <path> or --device <dev>"),
    };
    let mut spec = BuildSpec::new(&a.distro, output, a.workdir.clone());
    spec.confirmed_device = a.yes_erase;
    spec.data_size_mib = a.data_size_mib;
    spec.suite = a.suite;
    spec.archs = a.arch;
    spec.variants = a.variant;
    spec.persistence = a.persistence;
    spec.kernel_package = a.kernel_package;
    spec.mirror = a.mirror;
    spec.manifest = a.manifest;
    spec.selftest = a.selftest;
    spec.volume_label = a.label;
    spec.packages = a.packages;
    if let Some(f) = a.packages_file {
        let text =
            std::fs::read_to_string(&f).with_context(|| format!("reading {}", f.display()))?;
        spec.packages.extend(
            text.lines()
                .map(|l| l.split('#').next().unwrap_or("").trim())
                .filter(|l| !l.is_empty())
                .map(String::from),
        );
    }
    if let Some(helper) = a.helper {
        // The helper validates paths strictly, so hand it absolute ones.
        spec.workdir = std::path::absolute(&spec.workdir)?;
        if let Some(m) = spec.manifest {
            spec.manifest = Some(std::path::absolute(m)?);
        }
        spec.output = match spec.output {
            Output::Iso { path } => Output::Iso {
                path: std::path::absolute(path)?,
            },
            Output::Image { path, size_mib } => Output::Image {
                path: std::path::absolute(path)?,
                size_mib,
            },
            d => d,
        };
        let mut cmd: Vec<String> = Vec::new();
        if a.pkexec {
            cmd.push("pkexec".into());
        }
        cmd.push(helper.to_string_lossy().into_owned());
        let rep = reporter(verbose, None)?;
        janus_core::protocol::run_via_helper(
            &cmd,
            &janus_core::protocol::Request::Build { spec },
            &rep,
            None,
        )?;
        return Ok(());
    }
    let rep = reporter(verbose, Some(a.workdir.join("build.log.jsonl")))?;
    janus_core::build::build(&LocalRunner::default(), &rep, &spec)?;
    Ok(())
}

fn test_boot(verbose: bool, a: TestBootArgs) -> Result<()> {
    let rep = reporter(verbose, None)?;
    let t = BootTest {
        arch: a.arch,
        cdrom: a.iso,
        disks: a.disks,
        sector_size: a.sector_size,
        bios: a.bios,
        menu_entry: a.menu_entry,
        expect: a.expect.clone(),
        timeout: Duration::from_secs(a.timeout),
        memory_mib: a.memory,
        workdir: a.workdir,
    };
    let res = qemu::boot(&rep, &t)?;
    if let Some(p) = a.log {
        std::fs::write(p, &res.log)?;
    }
    // Print the interesting markers either way.
    for line in res.log.lines().filter(|l| l.contains("JANUS-")) {
        println!("{}", line.trim());
    }
    if res.ok() {
        println!("PASS: {} booted and showed all expected markers", a.arch);
        Ok(())
    } else {
        bail!("FAIL: {}: markers not seen: {:?}", a.arch, res.missing)
    }
}

fn persist_cmd(verbose: bool, a: PersistArgs) -> Result<()> {
    let rep = reporter(verbose, None)?;
    std::fs::create_dir_all(&a.out_dir)?;
    let mut spec = BuildSpec::new(
        &a.distro,
        Output::Iso {
            path: a.out_dir.join("unused.iso"),
        },
        a.out_dir.join("work"),
    );
    spec.archs = a.arch.clone();
    spec.variants = a.variant.clone();
    spec.persistence = a.persistence;
    let adapter = adapter::get(&a.distro)?;
    let targets = adapter::SystemTarget::resolve_all(
        adapter.as_ref(),
        adapter.default_suite(),
        &a.variant,
        &a.arch,
    )?;
    let ctx = Ctx {
        runner: &LocalRunner::default(),
        rep: &rep,
        spec: &spec,
    };
    let vols = adapter.persistence_volumes(a.persistence, &targets);
    if vols.is_empty() {
        println!("persistence mode needs no volumes");
    }
    for v in vols {
        let p = a.out_dir.join(format!("{}.img", v.label));
        persist::create_volume_image(&ctx, &p, a.size_mib, &v)?;
        println!("{}", p.display());
    }
    Ok(())
}

fn persist_add(verbose: bool, a: PersistAddArgs) -> Result<()> {
    let rep = reporter(verbose, None)?;
    let mut spec = BuildSpec::new(
        &a.distro,
        Output::Iso {
            path: a.target.clone(),
        },
        a.workdir.clone(),
    );
    spec.archs = a.arch;
    spec.variants = a.variant;
    spec.persistence = a.persistence;
    spec.data_size_mib = a.data_size_mib;
    spec.confirmed_device = a.yes_modify;
    let adapter = adapter::get(&a.distro)?;
    let ctx = Ctx {
        runner: &LocalRunner::default(),
        rep: &rep,
        spec: &spec,
    };
    let names =
        janus_core::hybrid::add_persistence(&ctx, adapter.as_ref(), &a.target, a.grow_to_mib)?;
    println!("added partitions: {}", names.join(", "));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doctor_fails_when_common_iso_tool_is_missing() {
        let rep = doctor_check(None, |t| t != "xorriso").unwrap();
        assert!(rep.missing_common);
        assert!(rep.ensure_ok(None).is_err());
    }

    #[test]
    fn doctor_succeeds_when_unused_adapter_tool_is_missing() {
        // Without debootstrap, ubuntu/debian are unavailable, while alpine stays ready.
        let rep = doctor_check(None, |t| t != "debootstrap").unwrap();
        assert!(!rep.missing_common);
        assert!(rep.usable_adapters >= 1);
        assert!(rep.ensure_ok(None).is_ok());
    }

    #[test]
    fn doctor_with_distro_fails_when_that_distro_tool_is_missing() {
        let rep = doctor_check(Some("ubuntu"), |t| t != "debootstrap").unwrap();
        assert_eq!(rep.usable_adapters, 0);
        assert!(rep.ensure_ok(Some("ubuntu")).is_err());
    }

    #[test]
    fn doctor_rejects_unknown_distro() {
        assert!(doctor_check(Some("no-such-distro"), |_| true).is_err());
    }

    #[test]
    fn doctor_fails_when_zero_adapters_are_usable() {
        let rep = doctor_check(None, |t| host::ISO_TOOLS.contains(&t)).unwrap();
        assert!(!rep.missing_common);
        assert_eq!(rep.usable_adapters, 0);
        assert!(rep.ensure_ok(None).is_err());
    }
}
