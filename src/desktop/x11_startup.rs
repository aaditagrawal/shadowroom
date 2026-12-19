//! GPUI 0.2.2 starts the X11 display timer when it handles MapNotify.
//! Its checked map request can leave that event buffered in XCB before
//! the event loop starts. Without another X event the first frame then
//! waits indefinitely, even when previews are ready.

use gpui::{App, Timer, Window};
use std::{sync::Arc, time::Duration};
use x11rb::{
    connection::Connection,
    protocol::xproto::{AtomEnum, ConnectionExt, EXPOSE_EVENT, EventMask, ExposeEvent},
};

pub(super) fn ensure_first_frame(window: &mut Window, cx: &mut App) {
    let pending = Arc::new(());
    let check = Arc::downgrade(&pending);
    // The first frame callback or closing the window cancels the fallback.
    window.on_next_frame(move |_, _| drop(pending));
    cx.background_executor()
        .spawn(async move {
            // Give the normal display loop about one refresh at 60 Hz.
            Timer::after(Duration::from_millis(16)).await;
            if check.upgrade().is_some() {
                let _ = request_expose();
            }
        })
        .detach();
}

// Use a separate connection so the event reaches the event loop's socket.
// GPUI 0.2.2 doesn't expose the XID via HasWindowHandle on X11. Find only
// this process's Shadowroom window and leave input focus to the manager.
fn request_expose() -> anyhow::Result<()> {
    let (conn, screen) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen].root;
    let pid = conn.intern_atom(true, b"_NET_WM_PID")?.reply()?.atom;
    let clients = conn.intern_atom(true, b"_NET_CLIENT_LIST")?.reply()?.atom;
    // Search the manager's most recent clients first. A bare X server
    // has only root children, and the client list can lag a new mapping.
    let mut windows = conn.query_tree(root)?.reply()?.children;
    if clients != 0 {
        let reply = conn
            .get_property(false, root, clients, AtomEnum::WINDOW, 0, 4096)?
            .reply()?;
        windows.extend(reply.value32().into_iter().flatten());
    }
    for window in windows.into_iter().rev() {
        let Ok(owner) = conn
            .get_property(false, window, pid, AtomEnum::CARDINAL, 0, 1)?
            .reply()
        else {
            continue;
        };
        if owner.value32().and_then(|mut it| it.next()) != Some(std::process::id()) {
            continue;
        }
        let class = conn
            .get_property(false, window, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 64)?
            .reply()?;
        if class.value.split(|&b| b == 0).next() == Some(super::APP_ID.as_bytes()) {
            let event = ExposeEvent {
                response_type: EXPOSE_EVENT,
                window,
                width: 1,
                height: 1,
                ..Default::default()
            };
            conn.send_event(false, window, EventMask::EXPOSURE, event)?
                .check()?;
            break;
        }
    }
    Ok(())
}
