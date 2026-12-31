//! Windows resources for the shipped `apple-notes.exe`: the app icon (packaging/windows/app.ico)
//! and a VERSIONINFO block. Built only for the MSVC Windows target when a resource compiler is
//! available (`rc.exe` from a Visual Studio developer shell, or `llvm-rc`); cross builds without
//! one skip it, so the binary still builds.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=packaging/windows/app.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc")
    {
        return;
    }
    // package-windows.sh points RC at a stub when no real compiler exists: nothing to embed then.
    let rc_tool = std::env::var("RC").ok().filter(|r| !r.contains("llvm-rc-stub")).or_else(|| {
        ["rc.exe", "llvm-rc"].iter().find(|t| which(t)).map(|t| t.to_string())
    });
    let Some(rc_tool) = rc_tool else { return };
    if rc_tool.ends_with("llvm-rc") && std::process::Command::new(&rc_tool).arg("--version").output().is_err() {
        return;
    }

    let root = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let icon = root.join("packaging").join("windows").join("app.ico").to_string_lossy().replace('\\', "/");
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let mut nums: Vec<&str> = version.split('-').next().unwrap_or(&version).split('.').collect();
    nums.resize(4, "0");
    let nums = nums.join(",");
    let rc = format!(
        r#"1 ICON "{icon}"
1 VERSIONINFO
FILEVERSION {nums}
PRODUCTVERSION {nums}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "FileDescription", "Apple Notes\0"
      VALUE "FileVersion", "{version}\0"
      VALUE "ProductName", "Apple Notes\0"
      VALUE "ProductVersion", "{version}\0"
      VALUE "OriginalFilename", "apple-notes.exe\0"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    );
    let source = out.join("apple-notes.rc");
    let resource = out.join("apple-notes.res");
    std::fs::write(&source, rc).unwrap();
    // llvm-rc wants `/fo <file>` and `--no-preprocess`; rc.exe uses `/nologo /fo <file>`.
    let mut cmd = std::process::Command::new(&rc_tool);
    if rc_tool.contains("llvm-rc") {
        cmd.arg("--no-preprocess");
    } else {
        cmd.arg("/nologo");
    }
    let status = cmd.arg("/fo").arg(&resource).arg(&source).status();
    if matches!(status, Ok(s) if s.success()) {
        println!("cargo:rustc-link-arg={}", resource.display());
    } else {
        println!("cargo:warning=could not compile Windows resources with {rc_tool}");
    }
}

fn which(tool: &str) -> bool {
    std::env::var("PATH").map(|p| std::env::split_paths(&p).any(|d| d.join(tool).is_file())).unwrap_or(false)
}
