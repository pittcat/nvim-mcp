//! macOS single-window capture for dedicated Kitty windows (KTD8, R11).
//!
//! The dedicated window is addressed by its verified CGWindowID through
//! `screencapture -l` (single-window filter / ScreenCaptureKit-backed capture).
//! Missing Screen Recording permission, missing tooling, or a changed window
//! identity is reported explicitly; there is no full-screen or simulated
//! fallback.

use std::path::Path;
#[cfg(target_os = "macos")]
use std::process::Command;

use super::super::artifacts::ArtifactError;
#[cfg(target_os = "macos")]
use super::capture::sanitize_native_error;

/// Capture one macOS window by its platform window id (CGWindowID).
#[cfg(target_os = "macos")]
pub fn capture_macos_window(
    platform_window_id: u64,
    forbidden: &[&Path],
) -> Result<Vec<u8>, ArtifactError> {
    let dir = tempfile::Builder::new()
        .prefix("nvim-mcp-native-capture-")
        .tempdir()
        .map_err(|error| {
            ArtifactError::Unavailable(format!("cannot prepare capture buffer: {error}"))
        })?;
    let path = dir.path().join("window.png");
    let args = vec![
        "-l".to_string(),
        platform_window_id.to_string(),
        "-o".to_string(),
        "-x".to_string(),
        "-t".to_string(),
        "png".to_string(),
        path.display().to_string(),
    ];
    let output = Command::new("/usr/sbin/screencapture")
        .args(&args)
        .output()
        .map_err(|error| {
            ArtifactError::Unavailable(format!("cannot run screencapture: {error}"))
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
            "macOS window capture failed: {reason}"
        )));
    }
    let bytes = std::fs::read(&path).map_err(|error| {
        ArtifactError::Unavailable(format!(
            "window capture produced no readable image: {error}"
        ))
    })?;
    if bytes.is_empty() {
        return Err(ArtifactError::Corrupt(
            "macOS window capture produced an empty image".to_string(),
        ));
    }
    Ok(bytes)
}

#[cfg(not(target_os = "macos"))]
#[allow(dead_code)]
pub fn capture_macos_window(
    _platform_window_id: u64,
    _forbidden: &[&Path],
) -> Result<Vec<u8>, ArtifactError> {
    Err(ArtifactError::Unavailable(
        "macOS window capture is only available on macOS".to_string(),
    ))
}
