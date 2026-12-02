// SPDX-License-Identifier: AGPL-3.0-or-later
//! Product UI design system. No transport, RF policy, persistence, or device writes.
//!
//! `theme` owns visual decisions, `font` owns text layout, `components` owns repeated
//! widgets, and `screens` composes widgets from presentation data. The same code
//! runs against a hardware framebuffer and the host preview framebuffer.
pub mod boot;
pub mod components;
pub mod font;
pub mod interaction;
pub mod live;
pub mod mixes;
pub mod modes;
pub mod screens;
pub mod source;
pub mod system;
pub mod theme;
pub mod updating;
