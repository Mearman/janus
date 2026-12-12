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
    Doctor,
    /// List supported distributions.
    Adapters,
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
    /// Distribution the medium was built from, so QEMU is given the CPU model its kernel needs.
    #[arg(long)]
    distro: Option<String>,
    /// Boot through legacy BIOS (SeaBIOS) instead of UEFI; amd64 and i386 only.
    #[arg(long)]
    bios: bool,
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
                println!("{id}\t(default suite: {})", a.default_suite());
            }
            Ok(())
        }
        Cmd::Doctor => doctor(),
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

fn doctor() -> Result<()> {
    let mut bad = false;
    println!("common tools:");
    for t in host::ISO_TOOLS {
        let ok = host::which(t);
        println!("{} {t}", if ok { "ok     " } else { "MISSING" });
        bad |= !ok;
    }
    for id in janus_core::adapters::ids() {
        let a = janus_core::adapters::get(id)?;
        for t in a.required_tools() {
            let ok = host::which(t);
            println!("{} {t}  (for {id})", if ok { "ok     " } else { "MISSING" });
            bad |= !ok;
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
    if bad {
        bail!("some required tools are missing");
    }
    Ok(())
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
    spec.persistence = a.persistence;
    spec.kernel_package = a.kernel_package;
    spec.mirror = a.mirror;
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
        cpu: match &a.distro {
            Some(d) => janus_core::adapter::get(d)?
                .qemu_cpu(a.arch)
                .map(String::from),
            None => None,
        },
        bios: a.bios,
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
    spec.persistence = a.persistence;
    let adapter = adapter::get(&a.distro)?;
    let ctx = Ctx {
        runner: &LocalRunner::default(),
        rep: &rep,
        spec: &spec,
    };
    let vols = adapter.persistence_volumes(a.persistence, &a.arch);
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
