// Locate the system Little CMS 2 library. Prefer pkg-config (Fedora's
// lcms2-devel ships lcms2.pc); fall back to the plain link name so a
// distro install without the .pc file still links.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=LCMS2_LIB_DIR");

    if let Ok(dir) = std::env::var("LCMS2_LIB_DIR") {
        println!("cargo:rustc-link-search=native={dir}");
        println!("cargo:rustc-link-lib=lcms2");
        return;
    }

    if let Ok(out) = std::process::Command::new("pkg-config")
        .args(["--libs", "--cflags", "lcms2"])
        .output()
    {
        if out.status.success() {
            let txt = String::from_utf8_lossy(&out.stdout);
            for tok in txt.split_whitespace() {
                if let Some(dir) = tok.strip_prefix("-L") {
                    println!("cargo:rustc-link-search=native={dir}");
                } else if let Some(lib) = tok.strip_prefix("-l") {
                    println!("cargo:rustc-link-lib={lib}");
                }
            }
            // If pkg-config gave no -l entry (unusual), link by name anyway.
            if !txt.contains("-l") {
                println!("cargo:rustc-link-lib=lcms2");
            }
            return;
        }
    }

    println!("cargo:rustc-link-lib=lcms2");
}