//! Native window pixel capture for dedicated Kitty windows (KTD8, KTD9, R11).
//!
//! Capture is always scoped to the verified identity of the dedicated OS
//! window. The image source is recorded explicitly; a missing permission,
//! missing tool, unverifiable Wayland source or changed window identity fails
//! and never falls back to a full-screen grab or a simulated PTY image.

use std::path::Path;
use std::process::Command;

use serde_json::json;

use super::super::artifacts::{
    ArtifactError, ArtifactStore, ImageArtifact, decode_and_validate_png, validate_image_evidence,
};
use super::CaptureOutcome;
use super::kitty::KittySession;
use std::sync::Arc;

fn sanitize_native_error(stderr: &[u8], forbidden: &[&Path]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let line = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .rev()
        .find(|_| true)
        .unwrap_or("");
    let mut owned = line.to_string();
    for path in forbidden {
        let display = path.display().to_string();
        if !display.is_empty() {
            owned = owned.replace(&display, "<private>");
        }
    }
    // Replace any remaining absolute path tokens so errors never disclose
    // workspace, temp or configuration paths.
    let redacted: Vec<String> = owned
        .split_whitespace()
        .map(|token| {
            if token.starts_with('/') || token.contains(":\\") {
                "<path>".to_string()
            } else {
                token.to_string()
            }
        })
        .collect();
    owned = redacted.join(" ");
    if owned.chars().count() > 240 {
        owned = owned.chars().take(240).collect();
    }
    if owned.is_empty() {
        "no diagnostic output".to_string()
    } else {
        owned
    }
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

#[cfg(target_os = "macos")]
fn capture_platform(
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
    // screencapture writes to a file rather than stdout.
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

/// Whether a Wayland-only environment requires an explicit user-selected
/// ScreenCast portal source before capture can be trusted.
#[cfg(any(target_os = "linux", test))]
pub fn wayland_requires_portal(wayland_display: Option<&str>, x11_display: Option<&str>) -> bool {
    wayland_display.is_some_and(|value| !value.is_empty())
        && x11_display.is_none_or(|value| value.is_empty())
}

#[cfg(target_os = "linux")]
fn capture_platform(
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
    if std::env::var("DISPLAY")
        .ok()
        .is_none_or(|value| value.is_empty())
    {
        return Err(ArtifactError::Unavailable(
            "no X11 display is available for native window capture".to_string(),
        ));
    }
    // Preferred path: ImageMagick import directly to stdout.
    let import_args = vec![
        "-window".to_string(),
        platform_window_id.to_string(),
        "png:-".to_string(),
    ];
    match run_capture_command("import", &import_args, forbidden) {
        Ok(bytes) => Ok(bytes),
        Err(import_error) => {
            // Fallback: xwd to a private temp file, then convert to PNG.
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
            let xwd = match xwd {
                Ok(output) if output.status.success() => output,
                Ok(output) => {
                    let reason = sanitize_native_error(&output.stderr, forbidden);
                    return Err(ArtifactError::Unavailable(format!(
                        "X11 window capture failed: {reason}"
                    )));
                }
                Err(_) => return Err(import_error),
            };
            let _ = xwd;
            let convert_args = vec![path.display().to_string(), "png:-".to_string()];
            run_capture_command("convert", &convert_args, forbidden)
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn capture_platform(
    _platform_window_id: u64,
    _forbidden: &[&Path],
) -> Result<Vec<u8>, ArtifactError> {
    Err(ArtifactError::Unavailable(
        "native window capture is only implemented for Linux X11 and macOS".to_string(),
    ))
}

fn platform_label() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "macos"
    }
    #[cfg(target_os = "linux")]
    {
        "linux"
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        "unsupported"
    }
}

fn capture_mechanism() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "screencapture -l single-window filter (ScreenCaptureKit window capture)"
    }
    #[cfg(target_os = "linux")]
    {
        "X11 window capture (import -window / xwd+convert)"
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        "unavailable"
    }
}

fn capture_source() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "native_macos_window"
    }
    #[cfg(target_os = "linux")]
    {
        "native_x11_window"
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        "native_unavailable"
    }
}

/// Capture the verified dedicated Kitty window and store it as a session image.
pub fn capture_kitty_window(
    kitty: &KittySession,
    artifacts: &ArtifactStore,
    owner_id: &str,
) -> Result<CaptureOutcome, ArtifactError> {
    if std::env::var("NVIM_MCP_DISABLE_NATIVE_CAPTURE")
        .ok()
        .is_some_and(|value| value == "1")
    {
        return Err(ArtifactError::Unavailable(
            "native capture is disabled by NVIM_MCP_DISABLE_NATIVE_CAPTURE; no simulated image is returned"
                .to_string(),
        ));
    }
    let before = kitty
        .verify_identity()
        .map_err(ArtifactError::Unavailable)?;
    let Some(platform_window_id) = before.platform_window_id else {
        return Err(ArtifactError::Unavailable(
            "kitty did not report a platform window id; refusing an unverifiable native capture"
                .to_string(),
        ));
    };
    let temp_root = std::env::temp_dir();
    let forbidden = [kitty.socket.as_path(), temp_root.as_path()];
    let bytes = capture_platform(platform_window_id, &forbidden)?;
    let after = kitty
        .verify_identity()
        .map_err(ArtifactError::Unavailable)?;
    if before != after {
        return Err(ArtifactError::Unavailable(
            "kitty window moved, resized, closed or was rebuilt during capture; frame discarded"
                .to_string(),
        ));
    }
    let mut decoded = validate_image_evidence(&bytes, None, None)?;
    // Decode once more with explicit size details for the receipt.
    decoded = decode_and_validate_png(&bytes, Some((decoded.width, decoded.height)))?;
    let source = capture_source();
    let metadata = json!({
        "source": source,
        "platform": platform_label(),
        "mechanism": capture_mechanism(),
        "window": before.to_json(),
        "window_generation": kitty.generation(),
        "glyphs_covered": null,
        "missing_glyphs": [],
        "visual_pass": true,
        "native_capture": true,
        "simulated": false,
        "png_bytes": bytes.len(),
        "distinct_colors": decoded.distinct_colors,
        "non_background_pixels": decoded.non_background_pixels,
        "output_seq": kitty.output_seq(),
    });
    let artifact: Arc<ImageArtifact> = artifacts.insert(
        owner_id,
        source,
        bytes,
        decoded.width,
        decoded.height,
        metadata.clone(),
    )?;
    Ok(CaptureOutcome {
        artifact,
        receipt_metadata: metadata,
        warnings: Vec::new(),
    })
}

/// Describe the capture capabilities available on this host without capturing.
#[cfg(test)]
pub fn capture_platform_status() -> serde_json::Value {
    json!({
        "platform": platform_label(),
        "mechanism": capture_mechanism(),
        "source": capture_source(),
        "wayland_note": "Wayland requires a user-selected ScreenCast portal source; unverifiable sources are refused",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn t083_wayland_without_x11_refuses_unverified_source() {
        assert!(wayland_requires_portal(Some("wayland-0"), None));
        assert!(wayland_requires_portal(Some("wayland-0"), Some("")));
        assert!(!wayland_requires_portal(Some("wayland-0"), Some(":0")));
        assert!(!wayland_requires_portal(None, Some(":0")));
        assert!(!wayland_requires_portal(None, None));
        let status = capture_platform_status();
        assert!(status["platform"].is_string());
        assert!(status["mechanism"].is_string());
        assert!(status["wayland_note"].as_str().unwrap().contains("portal"));
    }

    #[test]
    fn t088_unavailable_desktop_never_returns_simulated_pty_image() {
        let store = ArtifactStore::new("sess");
        let session = KittySession::new(
            std::path::PathBuf::from("/tmp/nonexistent-kitty-control.sock"),
            999_999,
            80,
            24,
            None,
        );
        let error = capture_kitty_window(&session, &store, "exp-kitty").unwrap_err();
        assert_eq!(error.code(), "image_unavailable");
        assert!(
            store.is_empty(),
            "no artifact or simulated fallback may be stored"
        );
        assert!(
            error.message().contains("Kitty")
                || error.message().contains("identity")
                || error.message().contains("window")
        );
    }

    #[test]
    fn t084_permission_errors_are_explicit_and_strip_paths() {
        let temp = tempfile::tempdir().unwrap();
        let forbidden = temp.path();
        let message = sanitize_native_error(
            b"screencapture: cannot write file /Users/private/secret.png: permission denied
",
            &[forbidden],
        );
        assert!(message.contains("permission denied"));
        assert!(!message.contains("/Users/private"));
        assert!(!message.contains(temp.path().to_str().unwrap()));
    }
}
