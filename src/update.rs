//! `kantui update`: replaces this binary with the latest release.

use anyhow::{bail, Context, Result};
use std::{
    env,
    process::{Command, Stdio},
};

/// The release this binary was built for, such as `v0.1.0-build.2`. Only set by the release
/// workflow.
const RELEASE: Option<&str> = option_env!("KANTUI_RELEASE");
const LATEST_URL: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/releases/latest");
/// The same script people install with: it picks the build and verifies its checksum.
const INSTALLER: &str = include_str!("../install.sh");

pub fn version() -> &'static str {
    RELEASE.unwrap_or(concat!(
        "v",
        env!("CARGO_PKG_VERSION"),
        " (built from source)"
    ))
}

pub fn update() -> Result<()> {
    let Some(current) = RELEASE else {
        bail!("this kantui was built from source; pull and rebuild it, or install a release");
    };
    let latest = latest_release()?;
    if latest == current {
        println!("kantui: {current} is already the latest");
        return Ok(());
    }

    // Resolved, so a symlinked kantui is updated where it really lives.
    let binary = env::current_exe()
        .and_then(|path| path.canonicalize())
        .context("could not find the installed kantui")?;
    let folder = match binary.parent() {
        Some(folder) if binary.ends_with("kantui") => folder,
        _ => bail!("{} is not named kantui, not replacing it", binary.display()),
    };
    println!("kantui: updating {current} to {latest}");
    let status = Command::new("sh")
        .args(["-c", INSTALLER])
        .env("KANTUI_INSTALL_DIR", folder)
        .status()
        .context("could not run the installer")?;
    if !status.success() {
        bail!("the update failed, {current} is still installed");
    }
    Ok(())
}

/// GitHub redirects `releases/latest` to the tag's page.
fn latest_release() -> Result<String> {
    let output = Command::new("curl")
        .args(["-fsSLI", "--proto", "=https", "--max-time", "20"])
        .args(["-o", "/dev/null", "-w", "%{url_effective}", LATEST_URL])
        .stderr(Stdio::inherit())
        .output()
        .context("could not run curl")?;
    if !output.status.success() {
        bail!("could not look up the latest release");
    }
    tag_from_url(&String::from_utf8_lossy(&output.stdout))
        .context("could not tell which release is the latest")
}

fn tag_from_url(url: &str) -> Option<String> {
    let (_, tag) = url.trim().rsplit_once("/releases/tag/")?;
    let allowed = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_');
    (!tag.is_empty() && tag.bytes().all(allowed)).then(|| tag.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_tag_a_release_page_is_for() {
        let tag = |url| tag_from_url(url);
        assert_eq!(
            tag("https://github.com/o/r/releases/tag/v0.1.0-build.2\n").as_deref(),
            Some("v0.1.0-build.2")
        );
        assert_eq!(tag("https://github.com/o/r/releases"), None);
        assert_eq!(tag("https://github.com/o/r/releases/tag/"), None);
        assert_eq!(tag("https://github.com/o/r/releases/tag/a\u{1b}[31m"), None);
    }
}
