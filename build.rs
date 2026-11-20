use std::{env, fs, path::PathBuf, process::Command};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=RC");
    println!("cargo:rerun-if-changed=packaging/windows/janjinha.ico");
    if env::var("CARGO_CFG_TARGET_OS")?.as_str() != "windows" {
        return Ok(());
    }
    let output = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo output directory"));
    let version = env::var("CARGO_PKG_VERSION")?;
    let major = env::var("CARGO_PKG_VERSION_MAJOR")?;
    let minor = env::var("CARGO_PKG_VERSION_MINOR")?;
    let patch = env::var("CARGO_PKG_VERSION_PATCH")?;
    let icon =
        PathBuf::from(env::var("CARGO_MANIFEST_DIR")?).join("packaging/windows/janjinha.ico");
    let icon = format!("{:?}", icon.to_string_lossy());
    let source = output.join("janjinha.rc");
    fs::write(
        &source,
        format!(
            r#"1 ICON {icon}
1 VERSIONINFO
FILEVERSION {major},{minor},{patch},0
PRODUCTVERSION {major},{minor},{patch},0
FILEOS 0x40004
FILETYPE 1
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "041604B0"
        BEGIN
            VALUE "FileDescription", "Janjinha - Compartilhamento de tela e audio"
            VALUE "FileVersion", "{version}"
            VALUE "InternalName", "Janjinha"
            VALUE "OriginalFilename", "Janjinha.exe"
            VALUE "ProductName", "Janjinha"
            VALUE "ProductVersion", "{version}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0416, 1200
    END
END
"#
        ),
    )?;
    let resource_tool = env::var_os("RC");
    let resource = if env::var("CARGO_CFG_TARGET_ENV")? == "msvc" {
        let resource = output.join("janjinha.res");
        let status = Command::new(resource_tool.unwrap_or_else(|| "rc.exe".into()))
            .args(["/nologo", "/fo"])
            .arg(&resource)
            .arg(&source)
            .status()?;
        if !status.success() {
            return Err(format!("rc.exe failed: {status}").into());
        }
        resource
    } else {
        let resource = output.join("janjinha-resource.o");
        let compiler = resource_tool.unwrap_or_else(|| {
            if cfg!(windows) {
                "windres".into()
            } else {
                format!(
                    "{}-w64-mingw32-windres",
                    env::var("CARGO_CFG_TARGET_ARCH").unwrap()
                )
                .into()
            }
        });
        let status = Command::new(compiler)
            .args(["-O", "coff", "-i"])
            .arg(&source)
            .arg("-o")
            .arg(&resource)
            .status()?;
        if !status.success() {
            return Err(format!("windres failed: {status}").into());
        }
        resource
    };
    println!("cargo:rustc-link-arg-bin=janjinha={}", resource.display());
    Ok(())
}
