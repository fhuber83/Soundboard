//! File drops on Wayland. winit 0.30 doesn't implement drag and drop there,
//! so this listens on winit's Wayland connection (its own event queue on a
//! thread) for `text/uri-list` drops onto the main window, with positions.

use std::collections::HashMap;
use std::io::Read;
use std::os::fd::AsFd;
use std::path::PathBuf;

use wayland_backend::client::{Backend, ObjectId};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_data_device::{self, WlDataDevice};
use wayland_client::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
use wayland_client::protocol::wl_data_offer::{self, WlDataOffer};
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, event_created_child};
use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use winit::window::Window;

const URI_LIST: &str = "text/uri-list";

/// A drag from another app over the window (positions in logical pixels).
#[derive(Debug)]
pub enum FileDrag {
    Hover(f64, f64),
    Leave,
    Drop(f64, f64, Vec<PathBuf>),
}

struct State {
    conn: Connection,
    send: Box<dyn Fn(FileDrag) + Send>,
    /// The main window's `wl_surface`.
    surface: ObjectId,
    version: u32,
    /// Mime types of each live offer.
    offers: HashMap<ObjectId, Vec<String>>,
    /// The offer being dragged over the window, if it has files.
    current: Option<WlDataOffer>,
    pos: (f64, f64),
}

/// Starts listening if `window` is a Wayland window; does nothing on X11.
pub fn start(window: &Window, send: impl Fn(FileDrag) + Send + 'static) -> anyhow::Result<()> {
    let (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(w)) = (
        window.display_handle()?.as_raw(),
        window.window_handle()?.as_raw(),
    ) else {
        return Ok(());
    };
    // SAFETY: the display stays alive while winit's event loop runs, i.e.
    // for the whole life of the app.
    let backend = unsafe { Backend::from_foreign_display(d.display.as_ptr().cast()) };
    let conn = Connection::from_backend(backend);
    // SAFETY: the pointer is the main window's live wl_surface.
    let surface = unsafe {
        ObjectId::from_ptr(
            wayland_client::protocol::wl_surface::WlSurface::interface(),
            w.surface.as_ptr().cast(),
        )
    }?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
    let qh = queue.handle();
    let manager: WlDataDeviceManager = globals.bind(&qh, 1..=3, ())?;
    let seat: WlSeat = globals.bind(&qh, 1..=1, ())?;
    let device = manager.get_data_device(&seat, &qh, ());
    let mut state = State {
        conn: conn.clone(),
        send: Box::new(send),
        surface,
        version: manager.version(),
        offers: HashMap::new(),
        current: None,
        pos: (0.0, 0.0),
    };
    std::thread::Builder::new()
        .name("wayland-dnd".into())
        .spawn(move || {
            let _keep = (manager, seat, device);
            while queue.blocking_dispatch(&mut state).is_ok() {}
            log::warn!("wayland file drops stopped");
        })?;
    Ok(())
}

impl State {
    fn forget(&mut self, offer: &WlDataOffer) {
        self.offers.remove(&offer.id());
        offer.destroy();
    }

    /// Reads the dropped file list.
    fn receive(&self, offer: &WlDataOffer) -> anyhow::Result<Vec<PathBuf>> {
        let (mut reader, writer) = std::io::pipe()?;
        offer.receive(URI_LIST.into(), writer.as_fd());
        drop(writer);
        self.conn.flush()?;
        let mut text = String::new();
        reader.read_to_string(&mut text)?;
        Ok(parse_uri_list(&text))
    }
}

/// `file://` URIs (one per line, `#` comments) → paths.
pub fn parse_uri_list(text: &str) -> Vec<PathBuf> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.strip_prefix("file://"))
        // file://host/path: the path starts at the first '/'.
        .filter_map(|rest| rest.find('/').map(|i| &rest[i..]))
        .map(|p| PathBuf::from(percent_decode(p)))
        .collect()
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(hex) = s.get(i + 1..i + 3)
            && let Ok(v) = u8::from_str_radix(hex, 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Dispatch<WlDataDevice, ()> for State {
    fn event(
        state: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::DataOffer { id } => {
                state.offers.insert(id.id(), Vec::new());
            }
            wl_data_device::Event::Enter {
                serial,
                surface,
                x,
                y,
                id,
            } => {
                let Some(offer) = id else { return };
                let files = surface.id() == state.surface
                    && state
                        .offers
                        .get(&offer.id())
                        .is_some_and(|m| m.iter().any(|m| m == URI_LIST));
                if !files {
                    offer.accept(serial, None);
                    return;
                }
                offer.accept(serial, Some(URI_LIST.into()));
                if state.version >= 3 {
                    offer.set_actions(DndAction::Copy, DndAction::Copy);
                }
                state.pos = (x, y);
                state.current = Some(offer);
                (state.send)(FileDrag::Hover(x, y));
            }
            wl_data_device::Event::Motion { x, y, .. } => {
                if state.current.is_some() {
                    state.pos = (x, y);
                    (state.send)(FileDrag::Hover(x, y));
                }
            }
            wl_data_device::Event::Leave => {
                if let Some(offer) = state.current.take() {
                    state.forget(&offer);
                    (state.send)(FileDrag::Leave);
                }
            }
            wl_data_device::Event::Drop => {
                let Some(offer) = state.current.take() else { return };
                let paths = state.receive(&offer).unwrap_or_else(|e| {
                    log::warn!("file drop: {e:#}");
                    Vec::new()
                });
                if state.version >= 3 {
                    offer.finish();
                }
                state.forget(&offer);
                let (x, y) = state.pos;
                (state.send)(FileDrag::Drop(x, y, paths));
            }
            // Clipboard offers: not ours to use (arboard has its own).
            wl_data_device::Event::Selection { id: Some(offer) } => state.forget(&offer),
            _ => {}
        }
    }

    event_created_child!(State, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
    ]);
}

impl Dispatch<WlDataOffer, ()> for State {
    fn event(
        state: &mut Self,
        offer: &WlDataOffer,
        event: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event
            && let Some(types) = state.offers.get_mut(&offer.id())
        {
            types.push(mime_type);
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wayland_client::protocol::wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSeat, ()> for State {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: wayland_client::protocol::wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlDataDeviceManager, ()> for State {
    fn event(
        _: &mut Self,
        _: &WlDataDeviceManager,
        _: wayland_client::protocol::wl_data_device_manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_uri_lists() {
        let text = "# comment\r\nfile:///home/me/My%20Sounds/air%23horn.mp3\r\nfile://host/tmp/x.wav\r\nhttp://example.com/a.mp3\r\n";
        assert_eq!(
            parse_uri_list(text),
            vec![
                PathBuf::from("/home/me/My Sounds/air#horn.mp3"),
                PathBuf::from("/tmp/x.wav"),
            ]
        );
        assert_eq!(percent_decode("%C3%A4%2"), "ä%2");
    }
}
