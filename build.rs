fn main() {
    println!("cargo:rerun-if-env-changed=CL2_RELEASE_PUBLIC_KEY");
    #[cfg(feature = "desktop")]
    slint_build::compile("ui/launcher.slint").expect("compile native launcher UI");
}
