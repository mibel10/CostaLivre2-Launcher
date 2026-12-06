fn main() {
    println!("cargo:rerun-if-env-changed=CL2_RELEASE_PUBLIC_KEY");
    #[cfg(feature = "desktop")]
    {
        slint_build::compile("ui/launcher.slint").expect("compile native launcher UI");
        if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
            windows_icon();
        }
    }
}

#[cfg(feature = "desktop")]
fn windows_icon() {
    use std::{env, fs, path::PathBuf, process::Command};
    println!("cargo:rerun-if-changed=assets/costa-livre-2.ico");
    println!("cargo:rerun-if-env-changed=RC");
    let target = env::var("TARGET").expect("Rust target");
    let folder = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo output path"));
    let rc = folder.join("costa-livre-2.rc");
    fs::copy("assets/costa-livre-2.ico", folder.join("costa-livre-2.ico")).expect("stage official icon");
    fs::write(&rc, "101 ICON \"costa-livre-2.ico\"\n").expect("write launcher resource");
    let (mut command, output) = if target.ends_with("-msvc") {
        let output = folder.join("costa-livre-2.res");
        let mut rc = env::var_os("RC").map(Command::new)
            .or_else(|| cc::windows_registry::find(&target, "rc.exe"))
            .or_else(find_windows_sdk_rc)
            .unwrap_or_else(|| Command::new("rc.exe"));
        rc.args(["/nologo", "/fo"]).arg(&output).arg("costa-livre-2.rc");
        (rc, output)
    } else {
        let output = folder.join("costa-livre-2.o");
        let tool = env::var_os("RC").unwrap_or_else(|| "x86_64-w64-mingw32-windres".into());
        let mut rc = Command::new(tool);
        rc.args(["-O", "coff", "-i", "costa-livre-2.rc", "-o"]).arg(&output);
        (rc, output)
    };
    let status = command.current_dir(folder).status().expect("run Windows resource compiler (rc.exe or windres)");
    assert!(status.success(), "Windows launcher icon resource did not compile");
    println!("cargo:rustc-link-arg-bin=costa-livre-launcher={}", output.display());
}

#[cfg(feature = "desktop")]
fn find_windows_sdk_rc() -> Option<std::process::Command> {
    let folder = std::path::PathBuf::from(std::env::var_os("ProgramFiles(x86)")?)
        .join("Windows Kits").join("10").join("bin");
    let newest = std::fs::read_dir(folder).ok()?.flatten()
        .filter_map(|entry| {
            let sdk = entry.file_name().into_string().ok()?;
            let version = sdk.split('.').map(str::parse::<u32>).collect::<Result<Vec<_>, _>>().ok()?;
            let binary = entry.path().join("x64").join("rc.exe");
            binary.is_file().then_some((version, binary))
        }).max_by(|(left, _), (right, _)| left.cmp(right))?;
    Some(std::process::Command::new(newest.1))
}
