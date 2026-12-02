use std::env;
use std::process::Command;

fn link_pkg(pkg_name: &str, fallback_lib: &str) {
    let pkg_config = env::var("PKG_CONFIG").unwrap_or_else(|_| "pkg-config".to_string());
    if let Ok(out) = Command::new(&pkg_config).args(["--libs", pkg_name]).output() {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout);
            let mut linked = false;
            for tok in s.split_whitespace() {
                if let Some(dir) = tok.strip_prefix("-L") {
                    println!("cargo:rustc-link-search=native={dir}");
                } else if let Some(lib) = tok.strip_prefix("-l") {
                    println!("cargo:rustc-link-lib={lib}");
                    linked = true;
                }
            }
            if linked {
                return;
            }
        }
    }
    println!("cargo:rustc-link-lib={fallback_lib}");
}

fn main() {
    println!("cargo:rerun-if-env-changed=PKG_CONFIG");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");
    link_pkg("libdrm", "drm");
    link_pkg("pam", "pam");
    link_pkg("libsystemd", "systemd");
}
