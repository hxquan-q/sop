#[path = "../solidcraft-cli/build_stamp.rs"]
mod build_stamp;
#[path = "../solidcraft-cli/evaluation_source.rs"]
mod evaluation_source;

/// The shared stamp permits "unknown". Release import caches need a resolved commit.
fn release_commit() -> Result<String, Box<dyn std::error::Error>> {
    const MISSING: &str = "release builds require a valid Git HEAD or BOM_VIEWER_SOURCE_COMMIT";
    let dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?);
    // As in build_stamp, never pick up a parent repository around a source archive.
    if !dir.join("../../.git").exists() {
        return Err(MISSING.into());
    }
    let out =
        std::process::Command::new("git").arg("-C").arg(&dir).args(["rev-parse", "--git-path", "logs/HEAD", "--verify", "HEAD^{commit}"]).output()?;
    if !out.status.success() {
        return Err(MISSING.into());
    }
    let mut lines = std::str::from_utf8(&out.stdout)?.lines();
    let log = lines.next().ok_or(MISSING)?;
    let commit = lines.next().ok_or(MISSING)?;
    println!("cargo:rerun-if-changed={}", dir.join(log).display());
    Ok(commit.to_owned())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // tr! stores the sorted catalogue index. Rebuild it together with the shell's language tables.
    println!("cargo:rerun-if-changed=../../assets/locales");
    println!("cargo:rerun-if-changed=../../crates/ui-text/locales");
    println!("cargo:rerun-if-changed=../solidcraft-cli/build_stamp.rs");
    println!("cargo:rerun-if-changed=../solidcraft-cli/evaluation_source.rs");
    // Source archives on the cross-compiler do not include .git.
    println!("cargo:rerun-if-env-changed=BOM_VIEWER_SOURCE_COMMIT");
    let commit = match std::env::var("BOM_VIEWER_SOURCE_COMMIT") {
        Ok(commit) => Some(commit),
        Err(std::env::VarError::NotPresent) if matches!(std::env::var("PROFILE").as_deref(), Ok("release" | "viewer-release")) => {
            Some(release_commit()?)
        }
        Err(std::env::VarError::NotPresent) => None,
        Err(err) => return Err(err.into()),
    };
    if let Some(commit) = commit {
        if commit.len() != 40 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("BOM_VIEWER_SOURCE_COMMIT or Git HEAD must be a full 40-digit hexadecimal commit".into());
        }
        println!("cargo:rustc-env=SOLIDCRAFT_COMMIT={commit}");
    } else {
        build_stamp::stamp();
    }
    evaluation_source::stamp();
    println!("cargo:rerun-if-changed=assets/bom.ico");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            println!("cargo:rustc-link-arg-bins=/STACK:16777216");
        } else {
            println!("cargo:rustc-link-arg-bins=-Wl,--stack,16777216");
        }
        let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").ok_or("missing build directory")?);
        let path = std::path::absolute("assets/bom.ico")?;
        let rc = out.join("bom.rc");
        let version = env!("CARGO_PKG_VERSION");
        let numbers = concat!(env!("CARGO_PKG_VERSION_MAJOR"), ",", env!("CARGO_PKG_VERSION_MINOR"), ",", env!("CARGO_PKG_VERSION_PATCH"), ",0");
        std::fs::write(
            &rc,
            format!(
                r#"1 ICON "{}"
1 VERSIONINFO
FILEVERSION {numbers}
PRODUCTVERSION {numbers}
FILETYPE 1
BEGIN
BLOCK "StringFileInfo"
BEGIN
BLOCK "040904B0"
BEGIN
VALUE "ProductName", "BOM Assembly Viewer"
VALUE "FileDescription", "BOM Assembly Viewer"
VALUE "ProductVersion", "{version}"
VALUE "FileVersion", "{version}"
END
END
END
"#,
                path.display().to_string().replace('\\', "/")
            ),
        )?;
        embed_resource::compile_for(&rc, ["bom-viewer"], embed_resource::NONE).manifest_required()?;
    }
    Ok(())
}
