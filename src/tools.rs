//! Installed languages / package managers and how to prune their caches.

use std::path::{Path, PathBuf};
use std::process::Command;

pub enum Step {
    /// Run the tool's own binary with these args.
    Run(&'static [&'static str]),
    /// Permanently delete the tool's cache dirs (they are re-downloaded on demand).
    RemoveCaches,
}

pub struct Tool {
    pub name: &'static str,
    pub bin: &'static str,
    /// Relative to $HOME.
    pub caches: &'static [&'static str],
    pub steps: &'static [Step],
}

use Step::*;

pub const TOOLS: &[Tool] = &[
    Tool { name: "npm", bin: "npm", caches: &[".npm"], steps: &[Run(&["cache", "clean", "--force"])] },
    Tool { name: "pnpm", bin: "pnpm", caches: &["Library/pnpm/store", ".pnpm-store"], steps: &[Run(&["store", "prune"])] },
    Tool { name: "Yarn", bin: "yarn", caches: &["Library/Caches/Yarn"], steps: &[Run(&["cache", "clean"])] },
    // `bun pm cache rm` refuses to run outside a project, so delete the cache directly.
    Tool { name: "Bun", bin: "bun", caches: &[".bun/install/cache"], steps: &[RemoveCaches] },
    Tool { name: "Deno", bin: "deno", caches: &["Library/Caches/deno"], steps: &[Run(&["clean"])] },
    Tool {
        name: "Rust (Cargo)",
        bin: "cargo",
        caches: &[".cargo/registry/cache", ".cargo/registry/src", ".cargo/git/checkouts", ".cargo/git/db"],
        steps: &[RemoveCaches],
    },
    Tool { name: "Go", bin: "go", caches: &["Library/Caches/go-build", "go/pkg/mod"], steps: &[Run(&["clean", "-cache", "-modcache"])] },
    Tool { name: "Python (pip)", bin: "pip3", caches: &["Library/Caches/pip"], steps: &[Run(&["cache", "purge"])] },
    Tool { name: "Python (uv)", bin: "uv", caches: &[".cache/uv"], steps: &[Run(&["cache", "prune"])] },
    Tool { name: "Conda", bin: "conda", caches: &["miniconda3/pkgs", "anaconda3/pkgs"], steps: &[Run(&["clean", "--all", "-y"])] },
    Tool { name: "Gradle", bin: "gradle", caches: &[".gradle/caches", ".gradle/wrapper/dists"], steps: &[RemoveCaches] },
    Tool { name: "Maven", bin: "mvn", caches: &[".m2/repository"], steps: &[RemoveCaches] },
    Tool { name: "Dart / Flutter", bin: "dart", caches: &[".pub-cache"], steps: &[Run(&["pub", "cache", "clean", "--force"])] },
    Tool { name: "Composer (PHP)", bin: "composer", caches: &["Library/Caches/composer", ".composer/cache"], steps: &[Run(&["clear-cache"])] },
    Tool { name: "CocoaPods", bin: "pod", caches: &["Library/Caches/CocoaPods"], steps: &[Run(&["cache", "clean", "--all"])] },
    Tool { name: "Homebrew", bin: "brew", caches: &["Library/Caches/Homebrew"], steps: &[Run(&["cleanup", "--prune=all"])] },
    Tool {
        name: "Xcode",
        bin: "xcrun",
        caches: &["Library/Developer/Xcode/DerivedData", "Library/Developer/CoreSimulator/Caches"],
        steps: &[RemoveCaches, Run(&["simctl", "delete", "unavailable"])],
    },
    Tool { name: "Docker", bin: "docker", caches: &[], steps: &[Run(&["system", "prune", "-f"])] },
];

/// Apps launched from Finder get a minimal PATH, so add the usual install locations.
pub fn search_path(home: &Path) -> String {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    for d in ["/opt/homebrew/bin", "/opt/homebrew/opt/rustup/bin", "/usr/local/bin", "/usr/local/go/bin", "/usr/bin", "/bin"] {
        dirs.push(d.into());
    }
    for d in [".cargo/bin", ".bun/bin", ".local/bin", ".deno/bin", "go/bin", ".volta/bin", "miniconda3/bin", "anaconda3/bin", "flutter/bin", ".rd/bin"] {
        dirs.push(home.join(d));
    }
    dirs.dedup();
    std::env::join_paths(dirs).unwrap().to_string_lossy().into_owned()
}

pub fn which(bin: &str, path: &str) -> Option<PathBuf> {
    std::env::split_paths(path).map(|d| d.join(bin)).find(|p| p.is_file())
}

impl Tool {
    pub fn cache_dirs(&self, home: &Path) -> Vec<PathBuf> {
        self.caches.iter().map(|c| home.join(c)).filter(|p| p.exists()).collect()
    }

    /// Installed if its binary is on PATH or it left caches behind (e.g. Gradle via wrapper).
    pub fn installed(&self, home: &Path, path: &str) -> bool {
        which(self.bin, path).is_some() || !self.cache_dirs(home).is_empty()
    }

    /// What will run, shown to the user before confirming.
    pub fn describe(&self) -> String {
        self.steps
            .iter()
            .map(|s| match s {
                Run(args) => format!("{} {}", self.bin, args.join(" ")),
                RemoveCaches => format!("borrar definitivamente: ~/{}", self.caches.join(", ~/")),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Runs every step, returning a log. Blocking: call from a worker thread.
    pub fn prune(&self, home: &Path, path: &str) -> String {
        let mut log = String::new();
        for step in self.steps {
            match step {
                Run(args) => {
                    let Some(bin) = which(self.bin, path) else {
                        log += &format!("{}: no está en el PATH, se omite `{}`\n", self.name, args.join(" "));
                        continue;
                    };
                    match Command::new(bin).args(*args).env("PATH", path).current_dir(home).output() {
                        Ok(o) => {
                            log += &String::from_utf8_lossy(&o.stdout);
                            log += &String::from_utf8_lossy(&o.stderr);
                            if !o.status.success() {
                                log += &format!("{} terminó con {}\n", self.name, o.status);
                            }
                        }
                        Err(e) => log += &format!("{}: {e}\n", self.name),
                    }
                }
                RemoveCaches => {
                    for dir in self.cache_dirs(home) {
                        match std::fs::remove_dir_all(&dir) {
                            Ok(()) => log += &format!("borrado {}\n", dir.display()),
                            Err(e) => log += &format!("{}: {e}\n", dir.display()),
                        }
                    }
                }
            }
        }
        log
    }
}
