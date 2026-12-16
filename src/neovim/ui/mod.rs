//! Neovim external UI event handling (KTD2, KTD3).
//!
//! This module contains pure models for the `ext_linegrid` screen: an ordered
//! event processor that turns `redraw` notification batches into immutable
//! frames, a bounded frame history shared by readers, and a stream owner that
//! routes notifications into that history.

pub mod grid;
pub mod history;
pub mod stream;

pub use grid::{Cell, Cursor, Frame, GridError, UiProcessor, collect_redraw_events};
pub use history::{
    FrameStore, HistoryError, ScreenDiff, WaitCondition, WaitEvent, WaitTracker, parse_condition,
};
pub use stream::UiRuntime;
