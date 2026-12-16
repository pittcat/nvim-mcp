//! Linux X11 and Wayland-source checks for native window capture (KTD8, R11).
//!
//! X11 capture is scoped to the verified Kitty platform window id and uses
//! ImageMagick `import` or `xwd` + `convert`. Wayland-only environments require
//! a user-selected ScreenCast portal source; a source that cannot be verified
//! is refused rather than replaced by a full-screen grab or simulated image.

#[cfg(target_os = "linux")]
use std::path::Path;
#[cfg(target_os = "linux")]
use std::process::Command;

#[cfg(target_os = "linux")]
use super::super::artifacts::ArtifactError;
#[cfg(target_os = "linux")]
use super::capture::sanitize_native_error;

/// Whether a Wayland-only environment requires an explicit user-selected
/// ScreenCast portal source before capture can be trusted.
#[cfg(any(target_os = "linux", test))]
pub fn wayland_requires_portal(wayland_display: Option<&str>, x11_display: Option<&str>) -> bool {
    wayland_display.is_some_and(|value| !value.is_empty())
        && x11_display.is_none_or(|value| value.is_empty())
}

#[cfg(target_os = "linux")]
fn run_capture_command(
    program: &str,
    args: &[String],
    forbidden: &[&Path],
) -> Result<Vec<u8>, ArtifactError> {
    let output = Command::new(program).args(args).output().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            ArtifactError::Unavailable(format!("native capture tool '{program}' is not installed"))
        } else {
            ArtifactError::Unavailable(format!(
                "cannot run native capture tool '{program}': {error}"
            ))
        }
    })?;
    if !output.status.success() {
        let reason = sanitize_native_error(&output.stderr, forbidden);
        let lower = reason.to_ascii_lowercase();
        if lower.contains("permission")
            || lower.contains("not authorized")
            || lower.contains("screen recording")
            || lower.contains("denied")
        {
            return Err(ArtifactError::Unavailable(format!(
                "native screen capture permission denied: {reason}"
            )));
        }
        return Err(ArtifactError::Unavailable(format!(
            "native window capture failed: {reason}"
        )));
    }
    if output.stdout.is_empty() {
        return Err(ArtifactError::Corrupt(
            "native capture produced no image data".to_string(),
        ));
    }
    Ok(output.stdout)
}

/// Capture one X11 window by platform id. Refuses Wayland-only and headless
/// environments and never substitutes a simulated or full-screen image.
#[cfg(target_os = "linux")]
pub fn capture_x11_window(
    platform_window_id: u64,
    forbidden: &[&Path],
) -> Result<Vec<u8>, ArtifactError> {
    let wayland = std::env::var("WAYLAND_DISPLAY").ok();
    let x11 = std::env::var("DISPLAY").ok();
    if wayland_requires_portal(wayland.as_deref(), x11.as_deref()) {
        return Err(ArtifactError::Unavailable(
            "Wayland capture requires user window selection through the ScreenCast portal; refusing to capture without a verified window source".to_string(),
        ));
    }
    if x11.is_none_or(|value| value.is_empty()) {
        return Err(ArtifactError::Unavailable(
            "no X11 display is available for native window capture".to_string(),
        ));
    }
    let import_args = vec![
        "-window".to_string(),
        platform_window_id.to_string(),
        "png:-".to_string(),
    ];
    match run_capture_command("import", &import_args, forbidden) {
        Ok(bytes) => Ok(bytes),
        Err(import_error) => {
            let dir = tempfile::Builder::new()
                .prefix("nvim-mcp-xwc-")
                .tempdir()
                .map_err(|error| {
                    ArtifactError::Unavailable(format!("cannot prepare xwd buffer: {error}"))
                })?;
            let path = dir.path().join("window.xwd");
            let xwd_args = vec![
                "-silent".to_string(),
                "-id".to_string(),
                platform_window_id.to_string(),
                "-out".to_string(),
                path.display().to_string(),
            ];
            let xwd = Command::new("xwd").args(&xwd_args).output();
            match xwd {
                Ok(output) if output.status.success() => {}
                Ok(output) => {
                    let reason = sanitize_native_error(&output.stderr, forbidden);
                    return Err(ArtifactError::Unavailable(format!(
                        "X11 window capture failed: {reason}"
                    )));
                }
                Err(_) => return Err(import_error),
            }
            let convert_args = vec![path.display().to_string(), "png:-".to_string()];
            run_capture_command("convert", &convert_args, forbidden)
        }
    }
}
