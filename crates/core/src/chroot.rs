//! A mounted chroot that is always torn down, even on error.

use crate::event::Reporter;
use crate::runner::{Cmd, Runner};
use anyhow::Result;
use std::path::{Path, PathBuf};

pub struct Chroot<'a> {
    root: PathBuf,
    runner: &'a dyn Runner,
    rep: &'a dyn Reporter,
    mounted: Vec<PathBuf>,
}

impl<'a> Chroot<'a> {
    pub fn enter(runner: &'a dyn Runner, rep: &'a dyn Reporter, root: &Path) -> Result<Self> {
        let mut c = Chroot {
            root: root.to_path_buf(),
            runner,
            rep,
            mounted: Vec::new(),
        };
        for (src, rel, kind) in [
            ("proc", "proc", "proc"),
            ("sysfs", "sys", "sysfs"),
            ("/dev", "dev", "bind"),
            ("devpts", "dev/pts", "devpts"),
        ] {
            let target = root.join(rel);
            std::fs::create_dir_all(&target)?;
            let cmd = if kind == "bind" {
                Cmd::new("mount").args(["--bind", src]).path(&target)
            } else {
                Cmd::new("mount").args(["-t", kind, src]).path(&target)
            };
            runner.run(rep, &cmd)?;
            c.mounted.push(target);
        }
        Ok(c)
    }

    /// Run a command inside the chroot with a non-interactive environment.
    pub fn run(&self, program: &str, args: &[&str]) -> Result<()> {
        self.runner.run(self.rep, &self.cmd(program, args))
    }

    /// Run a command inside the chroot with extra environment variables.
    pub fn run_with_env(
        &self,
        program: &str,
        args: &[&str],
        extra_env: &[(&str, &str)],
    ) -> Result<()> {
        let mut cmd = self.cmd(program, args);
        for &(k, v) in extra_env {
            cmd = cmd.env(k, v);
        }
        self.runner.run(self.rep, &cmd)
    }

    pub fn capture(&self, program: &str, args: &[&str]) -> Result<String> {
        self.runner.capture(self.rep, &self.cmd(program, args))
    }

    fn cmd(&self, program: &str, args: &[&str]) -> Cmd {
        Cmd::new("chroot")
            .path(&self.root)
            .arg(program)
            .args(args)
            .env("DEBIAN_FRONTEND", "noninteractive")
            .env("LANG", "C.UTF-8")
            .env(
                "PATH",
                "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
            )
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
}

impl Drop for Chroot<'_> {
    fn drop(&mut self) {
        for target in self.mounted.iter().rev() {
            let _ = self.runner.run(
                self.rep,
                &Cmd::new("umount").arg("-l").path(target).cleanup(),
            );
        }
    }
}
