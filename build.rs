fn main() {
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=assets/app.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let out = std::env::var("OUT_DIR").unwrap();
        let obj = format!("{out}/app.res");
        let status = std::process::Command::new("x86_64-w64-mingw32-windres")
            .args(["app.rc", "-O", "coff", "-o", &obj])
            .status()
            .expect("windres not found");
        assert!(status.success(), "windres failed");
        println!("cargo:rustc-link-arg={obj}");
    }
}
