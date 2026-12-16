//! Native window pixel capture for dedicated Kitty windows (KTD8, KTD9, R11).
//!
//! Capture is always scoped to the verified identity of the dedicated OS
//! window. The image source is recorded explicitly; a missing permission,
//! missing tool, unverifiable Wayland source or changed window identity fails
//! and never falls back to a full-screen grab or a simulated PTY image.

use std::path::Path;

use serde_json::json;

use super::super::artifacts::{
    ArtifactError, ArtifactStore, ImageArtifact, decode_and_validate_png, validate_image_evidence,
};
use super::CaptureOutcome;
use super::kitty::KittySession;
use std::sync::Arc;

#[cfg(any(target_os = "linux", test))]
pub use super::linux::wayland_requires_portal;

pub(super) fn sanitize_native_error(stderr: &[u8], forbidden: &[&Path]) -> String {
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

fn capture_platform(
    platform_window_id: u64,
    forbidden: &[&Path],
) -> Result<Vec<u8>, ArtifactError> {
    #[cfg(target_os = "macos")]
    {
        super::macos::capture_macos_window(platform_window_id, forbidden)
    }
    #[cfg(target_os = "linux")]
    {
        super::linux::capture_x11_window(platform_window_id, forbidden)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (platform_window_id, forbidden);
        Err(ArtifactError::Unavailable(
            "native window capture is only implemented for Linux X11 and macOS".to_string(),
        ))
    }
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
