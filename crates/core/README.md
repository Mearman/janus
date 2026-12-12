# janusboot-core

The library behind [janus](https://github.com/Mearman/janus): compose a Linux system for several CPU architectures and write it to one bootable ISO, raw disk image or device that boots each architecture natively. It is imported as `janus_core`.

```rust
use janus_core::{Arch, BuildSpec, Output};

let mut spec = BuildSpec::new(
    "alpine",
    Output::Iso { path: "janus.iso".into() },
    "janus-work".into(),
);
spec.archs = vec![Arch::Amd64, Arch::Arm64];
spec.validate().unwrap();
```

Running a build is `janus_core::build::build(&runner, &reporter, &spec)`, which needs a Linux host, root and the tools `janus doctor` lists. Progress arrives as `janus_core::event::Event` values through a `Reporter`, so a front end can render it however it likes. The command-line tool is the `janusboot` crate and installs as `janus`.
