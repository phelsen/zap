use async_channel::Receiver;
use gpui::{
    App, Application, Bounds, Context, MouseButton, Pixels, ScrollHandle, SharedString, Window,
    WindowBounds, WindowOptions, canvas, div, fill, point, prelude::*, px, rgb, size,
};

use crate::LogEntry;

struct LogView {
    entries: Vec<LogEntryView>,
    scroll: ScrollHandle,
    drag: Option<(Pixels, Pixels)>,
}

struct LogEntryView {
    summary: SharedString,
    details: SharedString,
    expanded: bool,
}

impl LogEntryView {
    fn new(text: String) -> Self {
        let text = text.trim_start_matches('\n');
        let (summary, details) = text.split_once('\n').unwrap_or((text, ""));
        Self {
            summary: summary.to_owned().into(),
            details: details.to_owned().into(),
            expanded: false,
        }
    }
}

// Map the scroll offset to a thumb that stays usable even for very long logs.
fn thumb_geometry(height: Pixels, max_scroll: Pixels, offset: Pixels) -> Option<(Pixels, Pixels)> {
    if height <= px(0.) || max_scroll <= px(0.) {
        return None;
    }
    let thumb_height = (height * (height / (height + max_scroll)))
        .max(px(24.))
        .min(height);
    let travel = height - thumb_height;
    let top = travel * (-offset / max_scroll).clamp(0., 1.);
    Some((top, thumb_height))
}

impl LogView {
    fn new(receiver: Receiver<LogEntry>, cx: &mut Context<Self>) -> Self {
        // Receive asynchronously and update the view only on GPUI's main thread.
        cx.spawn(async move |view, cx| {
            while let Ok(entry) = receiver.recv().await {
                if view
                    .update(cx, |view, cx| {
                        view.entries.push(LogEntryView::new(entry.text));
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.on_release(|_, cx| cx.quit()).detach();
        Self {
            entries: Vec::new(),
            scroll: ScrollHandle::new(),
            drag: None,
        }
    }
}

impl Render for LogView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scroll = self.scroll.clone();
        div()
            .id("log-window")
            .size_full()
            .bg(rgb(0xffffff))
            .text_color(rgb(0x202020))
            .flex()
            .on_mouse_move(cx.listener(|this, event: &gpui::MouseMoveEvent, _, cx| {
                if let Some((start_y, start_offset)) = this.drag {
                    if !event.dragging() {
                        this.drag = None;
                        return;
                    }
                    let max = this.scroll.max_offset().height;
                    let height = this.scroll.bounds().size.height;
                    if let Some((_, thumb_height)) = thumb_geometry(height, max, start_offset) {
                        let travel = height - thumb_height;
                        if travel > px(0.) {
                            let offset = (start_offset
                                - max * ((event.position.y - start_y) / travel))
                                .clamp(-max, px(0.));
                            this.scroll
                                .set_offset(point(this.scroll.offset().x, offset));
                            cx.notify();
                        }
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.drag = None),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.drag = None),
            )
            .child(
                div()
                    .id("logs")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .p_4()
                    .flex()
                    .flex_col()
                    .children(self.entries.iter().enumerate().map(|(index, entry)| {
                        let expanded = entry.expanded;
                        let mut card = div()
                            .w_full()
                            .flex_none()
                            .mb_3()
                            .p_3()
                            .border_1()
                            .border_color(rgb(0xcccccc))
                            .child(
                                div()
                                    .w_full()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            if let Some(entry) = this.entries.get_mut(index) {
                                                entry.expanded = !entry.expanded;
                                                cx.notify();
                                            }
                                        }),
                                    )
                                    .child(if expanded { "- " } else { "+ " })
                                    .child(entry.summary.clone()),
                            );
                        if expanded && !entry.details.is_empty() {
                            card = card.child(div().mt_2().child(entry.details.clone()));
                        }
                        card
                    })),
            )
            .child(
                div()
                    .id("scrollbar")
                    .flex_none()
                    .w(px(16.))
                    .h_full()
                    .bg(rgb(0xf0f0f0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                            let bounds = this.scroll.bounds();
                            let max = this.scroll.max_offset().height;
                            let offset = this.scroll.offset().y;
                            if let Some((top, thumb_height)) =
                                thumb_geometry(bounds.size.height, max, offset)
                            {
                                let y = event.position.y - bounds.origin.y;
                                let travel = bounds.size.height - thumb_height;
                                // Clicking the track moves the thumb; dragging it preserves the grab point.
                                let offset =
                                    if (y < top || y > top + thumb_height) && travel > px(0.) {
                                        -max * ((y - thumb_height / 2.) / travel).clamp(0., 1.)
                                    } else {
                                        offset
                                    };
                                this.scroll
                                    .set_offset(point(this.scroll.offset().x, offset));
                                this.drag = Some((event.position.y, offset));
                                cx.notify();
                            }
                        }),
                    )
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, _, window, _| {
                                // Read the handle after layout, so new logs and resizes update the thumb.
                                if let Some((top, height)) = thumb_geometry(
                                    bounds.size.height,
                                    scroll.max_offset().height,
                                    scroll.offset().y,
                                ) {
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            bounds.origin + point(px(3.), top),
                                            size(bounds.size.width - px(6.), height),
                                        ),
                                        rgb(0x888888),
                                    ));
                                }
                            },
                        )
                        .size_full(),
                    ),
            )
    }
}

pub(crate) fn run(receiver: Receiver<LogEntry>) {
    Application::new().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(800.), px(600.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            move |_, cx| cx.new(|cx| LogView::new(receiver, cx)),
        )
        .expect("could not open the catchzap window");
        cx.activate(true);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrollbar_thumb_tracks_scroll_and_clamps_to_the_track() {
        assert_eq!(thumb_geometry(px(100.), px(0.), px(0.)), None);
        assert_eq!(thumb_geometry(px(0.), px(100.), px(0.)), None);
        assert_eq!(
            thumb_geometry(px(100.), px(100.), px(0.)),
            Some((px(0.), px(50.)))
        );
        assert_eq!(
            thumb_geometry(px(100.), px(100.), px(-100.)),
            Some((px(50.), px(50.)))
        );
        assert_eq!(
            thumb_geometry(px(100.), px(1000.), px(-2000.)),
            Some((px(76.), px(24.)))
        );
    }
}
