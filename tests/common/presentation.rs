// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A client of `wp_presentation`, and subsurfaces.

use std::time::Duration;

use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum,
    protocol::{wl_subcompositor::WlSubcompositor, wl_subsurface::WlSubsurface, wl_surface::WlSurface},
};
use wayland_protocols::wp::presentation_time::client::{
    wp_presentation::{self, WpPresentation},
    wp_presentation_feedback::{self, Kind, WpPresentationFeedback},
};

use super::{ClientState, TestClient};

#[derive(Debug, Clone, PartialEq)]
pub struct Presented {
    /// Protocol IDs of the outputs.
    pub outputs: Vec<u32>,
    pub time: Duration,
    /// Nanoseconds.
    pub refresh: u32,
    pub sequence: u64,
    pub flags: Kind,
}

/// What a client heard.
#[derive(Debug, Default)]
pub struct PresentationEvents {
    pub clock: Option<u32>,
    /// `sync_output`s of feedback without an answer yet, by index.
    outputs: Vec<Vec<u32>>,
    /// The answers, by index: `None` for `discarded`.
    pub answers: Vec<Vec<Option<Presented>>>,
}

impl TestClient {
    pub fn presentation(&mut self, version: u32) -> WpPresentation {
        self.bind_global("wp_presentation", version, ())
    }

    /// Asks for feedback for a surface's next commit. Returns its index.
    pub fn feedback(&mut self, presentation: &WpPresentation, surface: &WlSurface) -> usize {
        let index = self.state.presentation.answers.len();
        self.state.presentation.answers.push(Vec::new());
        self.state.presentation.outputs.push(Vec::new());
        presentation.feedback(surface, &self.qh, index);
        index
    }

    /// The only answer so far, if any: `None` for `discarded`.
    pub fn answer(&self, index: usize) -> Option<Option<Presented>> {
        let answers = &self.state.presentation.answers[index];
        assert!(answers.len() <= 1, "more than one answer: {answers:?}");
        answers.first().cloned()
    }

    #[track_caller]
    pub fn presented(&self, index: usize) -> Presented {
        self.answer(index).expect("an answer").expect("presented")
    }

    /// A subsurface of `parent` at `(x, y)`, in sync with it.
    pub fn subsurface(&mut self, parent: &WlSurface, (x, y): (i32, i32)) -> (WlSurface, WlSubsurface) {
        let subcompositor: WlSubcompositor = self.bind_global("wl_subcompositor", 1, ());
        let surface = self.state.compositor().create_surface(&self.qh, ());
        let subsurface = subcompositor.get_subsurface(&surface, parent, &self.qh, ());
        subsurface.set_position(x, y);
        (surface, subsurface)
    }

    /// Attaches and commits a new buffer.
    pub fn draw(&self, surface: &WlSurface, size: (i32, i32), color: u32) {
        let buffer = self.buffer(size, color);
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, size.0, size.1);
        surface.commit();
    }
}

wayland_client::delegate_noop!(ClientState: ignore WlSubcompositor);
wayland_client::delegate_noop!(ClientState: ignore WlSubsurface);

impl Dispatch<WpPresentation, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &WpPresentation,
        event: wp_presentation::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation::Event::ClockId { clk_id } = event {
            state.presentation.clock = Some(clk_id);
        }
    }
}

impl Dispatch<WpPresentationFeedback, usize> for ClientState {
    fn event(
        state: &mut Self,
        _: &WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wp_presentation_feedback::Event;
        let events = &mut state.presentation;
        let answer = match event {
            Event::SyncOutput { output } => {
                events.outputs[*index].push(output.id().protocol_id());
                return;
            }
            Event::Presented {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
                refresh,
                seq_hi,
                seq_lo,
                flags,
            } => Some(Presented {
                outputs: std::mem::take(&mut events.outputs[*index]),
                time: Duration::new((u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo), tv_nsec),
                refresh,
                sequence: (u64::from(seq_hi) << 32) | u64::from(seq_lo),
                flags: match flags {
                    WEnum::Value(flags) => flags,
                    WEnum::Unknown(flags) => panic!("unknown flags {flags:#x}"),
                },
            }),
            Event::Discarded => None,
            other => panic!("unexpected {other:?}"),
        };
        events.answers[*index].push(answer);
    }
}
