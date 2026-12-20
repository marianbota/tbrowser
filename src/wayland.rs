use std::collections::HashMap;
use std::os::unix::io::{AsFd, AsRawFd, OwnedFd, RawFd};
use std::ptr;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{Context, Result};
use wayland_protocols::xdg::shell::server::{
    xdg_popup::{self, XdgPopup},
    xdg_positioner::{self, XdgPositioner},
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, State as ToplevelState, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
};
use wayland_server::backend::{ClientData, ClientId, DisconnectReason, ObjectId};
use wayland_server::protocol::{
    wl_buffer::{self, WlBuffer},
    wl_callback::{self, WlCallback},
    wl_compositor::{self, WlCompositor},
    wl_data_device::{self, WlDataDevice},
    wl_data_device_manager::{self, WlDataDeviceManager},
    wl_data_source::{self, WlDataSource},
    wl_keyboard::{self, KeyState, KeymapFormat, WlKeyboard},
    wl_output::{self, Subpixel, Transform, WlOutput},
    wl_pointer::{self, Axis, AxisSource, ButtonState, WlPointer},
    wl_region::{self, WlRegion},
    wl_seat::{self, Capability, WlSeat},
    wl_shm::{self, Format, WlShm},
    wl_shm_pool::{self, WlShmPool},
    wl_subcompositor::{self, WlSubcompositor},
    wl_subsurface::{self, WlSubsurface},
    wl_surface::{self, WlSurface},
};
use wayland_server::{
    Client, DataInit, Dispatch, Display, DisplayHandle, GlobalDispatch, ListeningSocket, New,
    Resource, WEnum,
};

use crate::input::{KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use crate::xkb;

struct DefaultClientData;

impl ClientData for DefaultClientData {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

struct ShmPool {
    fd: OwnedFd,
    ptr: *mut u8,
    size: usize,
}

unsafe impl Send for ShmPool {}

impl ShmPool {
    fn new(fd: OwnedFd, size: usize) -> Result<Self> {
        let ptr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                size.max(1),
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error()).context("mmap wl_shm_pool failed");
        }
        Ok(Self {
            fd,
            ptr: ptr.cast(),
            size,
        })
    }

    fn resize(&mut self, new_size: usize) {
        if new_size <= self.size {
            return;
        }
        let new_ptr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                new_size,
                libc::PROT_READ,
                libc::MAP_SHARED,
                self.fd.as_raw_fd(),
                0,
            )
        };
        if new_ptr == libc::MAP_FAILED {
            return;
        }
        unsafe {
            libc::munmap(self.ptr.cast(), self.size.max(1));
        }
        self.ptr = new_ptr.cast();
        self.size = new_size;
    }

    fn copy_buffer_to_rgba(&self, buf: &ShmBuffer) -> Option<Vec<u8>> {
        if buf.width <= 0 || buf.height <= 0 || buf.offset < 0 || buf.stride <= 0 {
            return None;
        }
        let width = buf.width as usize;
        let height = buf.height as usize;
        let stride = buf.stride as usize;
        let offset = buf.offset as usize;
        let required = offset.checked_add(stride.checked_mul(height)?)?;
        if required > self.size || stride < width * 4 {
            return None;
        }
        let src = unsafe { std::slice::from_raw_parts(self.ptr.add(offset), stride * height) };
        let is_opaque = buf.format == Format::Xrgb8888;
        let mut out = vec![0u8; width * height * 4];
        convert_bgra_slice_to_rgba(src, &mut out, width, height, stride, is_opaque);
        Some(out)
    }
}

impl Drop for ShmPool {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.ptr.cast(), self.size.max(1));
        }
    }
}

#[derive(Clone)]
struct ShmBuffer {
    resource: WlBuffer,
    pool: Arc<Mutex<ShmPool>>,
    offset: i32,
    width: i32,
    height: i32,
    stride: i32,
    format: Format,
}

#[derive(Debug, Default, Clone)]
struct SurfacePending {
    buffer: Option<Option<ObjectId>>,
    callbacks: Vec<WlCallback>,
}

#[derive(Debug, Default)]
struct SurfaceData {
    resource: Option<WlSurface>,
    pending: SurfacePending,
    rgba: Vec<u8>,
    width: u32,
    height: u32,
    has_buffer: bool,
    children_below: Vec<ObjectId>,
    children_above: Vec<ObjectId>,
}

#[derive(Debug)]
struct SubsurfaceData {
    parent_id: ObjectId,
    x: i32,
    y: i32,
}

#[derive(Debug, Default, Clone, Copy)]
struct PositionerData {
    width: i32,
    height: i32,
    anchor_x: i32,
    anchor_y: i32,
    anchor_w: i32,
    anchor_h: i32,
    offset_x: i32,
    offset_y: i32,
}

impl PositionerData {
    fn compute_rect(&self, viewport_w: u32, viewport_h: u32) -> (i32, i32, i32, i32) {
        let raw_x = self.anchor_x + self.offset_x;
        let raw_y = self.anchor_y + self.anchor_h + self.offset_y;
        clamp_popup_rect(raw_x, raw_y, self.width.max(1), self.height.max(1), viewport_w, viewport_h)
    }
}

#[derive(Debug)]
struct XdgSurfaceData {
    resource: XdgSurface,
    wl_surface_id: ObjectId,
    initial_configure_sent: bool,
}

#[derive(Debug)]
struct ToplevelData {
    resource: XdgToplevel,
    xdg_surface_id: ObjectId,
    wl_surface_id: ObjectId,
}

#[derive(Debug)]
struct PopupData {
    resource: XdgPopup,
    xdg_surface_id: ObjectId,
    wl_surface_id: ObjectId,
    parent_wl_surface_id: Option<ObjectId>,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

pub struct CompositorState {
    width_px: u32,
    height_px: u32,
    start_time: Instant,
    serial: u32,
    dirty: bool,
    canvas: Vec<u8>,

    pools: HashMap<ObjectId, Arc<Mutex<ShmPool>>>,
    buffers: HashMap<ObjectId, ShmBuffer>,
    surfaces: HashMap<ObjectId, SurfaceData>,
    subsurfaces: HashMap<ObjectId, SubsurfaceData>,
    positioners: HashMap<ObjectId, PositionerData>,

    xdg_surfaces: HashMap<ObjectId, XdgSurfaceData>,
    wl_to_xdg: HashMap<ObjectId, ObjectId>,
    toplevels: HashMap<ObjectId, ToplevelData>,
    toplevel_order: Vec<ObjectId>,
    popups: HashMap<ObjectId, PopupData>,
    popup_order: Vec<ObjectId>,

    frame_callbacks: Vec<WlCallback>,
    outputs: Vec<WlOutput>,
    pointers: Vec<WlPointer>,
    keyboards: Vec<WlKeyboard>,
    pointer_focus: Option<ObjectId>,
    keyboard_focus: Option<ObjectId>,
    keymap_string: String,
    active_mods: u32,
}

impl CompositorState {
    fn new(width_px: u32, height_px: u32) -> Result<Self> {
        let keymap_string = xkb::generate_us_keymap()?;
        Ok(Self {
            width_px: width_px.max(1),
            height_px: height_px.max(1),
            start_time: Instant::now(),
            serial: 1,
            dirty: false,
            canvas: vec![0u8; (width_px.max(1) * height_px.max(1) * 4) as usize],
            pools: HashMap::new(),
            buffers: HashMap::new(),
            surfaces: HashMap::new(),
            subsurfaces: HashMap::new(),
            positioners: HashMap::new(),
            xdg_surfaces: HashMap::new(),
            wl_to_xdg: HashMap::new(),
            toplevels: HashMap::new(),
            toplevel_order: Vec::new(),
            popups: HashMap::new(),
            popup_order: Vec::new(),
            frame_callbacks: Vec::new(),
            outputs: Vec::new(),
            pointers: Vec::new(),
            keyboards: Vec::new(),
            pointer_focus: None,
            keyboard_focus: None,
            keymap_string,
            active_mods: 0,
        })
    }

    fn next_serial(&mut self) -> u32 {
        self.serial = self.serial.wrapping_add(1).max(1);
        self.serial
    }

    fn elapsed_ms(&self) -> u32 {
        self.start_time.elapsed().as_millis() as u32
    }

    fn active_toplevel_wl(&self) -> Option<ObjectId> {
        self.toplevel_order
            .last()
            .and_then(|id| self.toplevels.get(id))
            .map(|t| t.wl_surface_id.clone())
    }

    fn send_toplevel_configure(&mut self, toplevel_id: &ObjectId) {
        let serial = self.next_serial();
        let (w, h) = (self.width_px as i32, self.height_px as i32);
        let Some(tl) = self.toplevels.get(toplevel_id) else {
            return;
        };
        let tl_res = tl.resource.clone();
        let xdg_id = tl.xdg_surface_id.clone();
        let states = [ToplevelState::Maximized, ToplevelState::Activated]
            .into_iter()
            .flat_map(|s| (s as u32).to_ne_bytes())
            .collect::<Vec<u8>>();
        tl_res.configure(w, h, states);
        if let Some(xs) = self.xdg_surfaces.get_mut(&xdg_id) {
            xs.initial_configure_sent = true;
            xs.resource.configure(serial);
        }
    }

    fn send_popup_configure(&mut self, popup_id: &ObjectId) {
        let serial = self.next_serial();
        let Some(p) = self.popups.get(popup_id) else {
            return;
        };
        let popup_res = p.resource.clone();
        let xdg_id = p.xdg_surface_id.clone();
        let (x, y, w, h) = (p.x, p.y, p.w, p.h);
        popup_res.configure(x, y, w, h);
        if let Some(xs) = self.xdg_surfaces.get_mut(&xdg_id) {
            xs.initial_configure_sent = true;
            xs.resource.configure(serial);
        }
    }

    fn commit_surface(&mut self, wl_id: &ObjectId) {
        // Trigger initial configure for newly created xdg_surfaces before buffer mapping.
        if let Some(xdg_id) = self.wl_to_xdg.get(wl_id).cloned() {
            let needs_cfg = self
                .xdg_surfaces
                .get(&xdg_id)
                .is_some_and(|xs| !xs.initial_configure_sent);
            if needs_cfg {
                if let Some(tl_id) = self
                    .toplevel_order
                    .iter()
                    .find(|id| self.toplevels.get(*id).is_some_and(|t| t.xdg_surface_id == xdg_id))
                    .cloned()
                {
                    self.send_toplevel_configure(&tl_id);
                } else if let Some(p_id) = self
                    .popup_order
                    .iter()
                    .find(|id| self.popups.get(*id).is_some_and(|p| p.xdg_surface_id == xdg_id))
                    .cloned()
                {
                    self.send_popup_configure(&p_id);
                }
            }
        }

        let (attached, cbs) = match self.surfaces.get_mut(wl_id) {
            Some(s) => (s.pending.buffer.take(), std::mem::take(&mut s.pending.callbacks)),
            None => return,
        };
        self.frame_callbacks.extend(cbs);

        if let Some(buf_opt) = attached {
            match buf_opt {
                Some(buf_id) => {
                    if let Some(buf) = self.buffers.get(&buf_id).cloned() {
                        let rgba = buf
                            .pool
                            .lock()
                            .ok()
                            .and_then(|pool| pool.copy_buffer_to_rgba(&buf));
                        if let Some(rgba) = rgba {
                            if let Some(s) = self.surfaces.get_mut(wl_id) {
                                s.rgba = rgba;
                                s.width = buf.width as u32;
                                s.height = buf.height as u32;
                                s.has_buffer = true;
                            }
                            self.dirty = true;
                        }
                        buf.resource.release();
                    }
                }
                None => {
                    if let Some(s) = self.surfaces.get_mut(wl_id) {
                        s.rgba.clear();
                        s.width = 0;
                        s.height = 0;
                        s.has_buffer = false;
                    }
                    self.dirty = true;
                }
            }
        }
    }

    fn blit_surface_tree(&self, canvas: &mut [u8], wl_id: &ObjectId, origin_x: i32, origin_y: i32) {
        let Some(surf) = self.surfaces.get(wl_id) else {
            return;
        };
        for child_id in &surf.children_below {
            if let Some(sub) = self.subsurfaces.get(child_id) {
                self.blit_surface_tree(canvas, child_id, origin_x + sub.x, origin_y + sub.y);
            }
        }
        if surf.has_buffer && surf.width > 0 && surf.height > 0 {
            blit_premultiplied_rgba(
                canvas,
                self.width_px,
                self.height_px,
                &surf.rgba,
                surf.width,
                surf.height,
                origin_x,
                origin_y,
            );
        }
        for child_id in &surf.children_above {
            if let Some(sub) = self.subsurfaces.get(child_id) {
                self.blit_surface_tree(canvas, child_id, origin_x + sub.x, origin_y + sub.y);
            }
        }
    }

    fn composite_if_dirty(&mut self) -> Option<&[u8]> {
        if !self.dirty {
            return None;
        }
        self.dirty = false;
        let expected = (self.width_px * self.height_px * 4) as usize;
        if self.canvas.len() != expected {
            self.canvas.resize(expected, 0);
        }
        // Solid dark background so transparent regions look clean.
        for px in self.canvas.as_chunks_mut::<4>().0 {
            px[0] = 0x18;
            px[1] = 0x18;
            px[2] = 0x18;
            px[3] = 0xff;
        }

        // Borrow workaround: copy IDs before mutably borrowing canvas.
        let mut canvas = std::mem::take(&mut self.canvas);
        if let Some(tl_wl) = self.active_toplevel_wl() {
            self.blit_surface_tree(&mut canvas, &tl_wl, 0, 0);
        }
        let popups: Vec<(ObjectId, i32, i32)> = self
            .popup_order
            .iter()
            .filter_map(|id| {
                self.popups
                    .get(id)
                    .map(|p| (p.wl_surface_id.clone(), p.x, p.y))
            })
            .collect();
        for (p_wl, px, py) in popups {
            self.blit_surface_tree(&mut canvas, &p_wl, px, py);
        }
        self.canvas = canvas;
        Some(&self.canvas)
    }

    fn ensure_pointer_focus(&mut self, target_wl: &ObjectId, x: f64, y: f64) {
        if self.pointer_focus.as_ref() == Some(target_wl) {
            return;
        }
        let serial = self.next_serial();
        if let Some(old_id) = self.pointer_focus.take() {
            if let Some(old_res) = self.surfaces.get(&old_id).and_then(|s| s.resource.clone()) {
                for p in &self.pointers {
                    if p.id().same_client_as(&old_id) {
                        p.leave(serial, &old_res);
                    }
                }
            }
        }
        if let Some(new_res) = self.surfaces.get(target_wl).and_then(|s| s.resource.clone()) {
            let serial = self.next_serial();
            for p in &self.pointers {
                if p.id().same_client_as(target_wl) {
                    p.enter(serial, &new_res, x, y);
                }
            }
            self.pointer_focus = Some(target_wl.clone());
        }
    }

    fn ensure_keyboard_focus(&mut self, target_wl: &ObjectId) {
        if self.keyboard_focus.as_ref() == Some(target_wl) {
            return;
        }
        let serial = self.next_serial();
        if let Some(old_id) = self.keyboard_focus.take() {
            if let Some(old_res) = self.surfaces.get(&old_id).and_then(|s| s.resource.clone()) {
                for k in &self.keyboards {
                    if k.id().same_client_as(&old_id) {
                        k.leave(serial, &old_res);
                    }
                }
            }
        }
        if let Some(new_res) = self.surfaces.get(target_wl).and_then(|s| s.resource.clone()) {
            let serial = self.next_serial();
            for k in &self.keyboards {
                if k.id().same_client_as(target_wl) {
                    k.enter(serial, &new_res, Vec::new());
                }
            }
            self.keyboard_focus = Some(target_wl.clone());
        }
    }

    fn hit_test_surface(&self, px: u32, py: u32) -> Option<(ObjectId, f64, f64)> {
        let (x, y) = (px as i32, py as i32);
        for id in self.popup_order.iter().rev() {
            if let Some(p) = self.popups.get(id) {
                if x >= p.x && x < p.x + p.w && y >= p.y && y < p.y + p.h {
                    return Some((p.wl_surface_id.clone(), f64::from(x - p.x), f64::from(y - p.y)));
                }
            }
        }
        self.active_toplevel_wl()
            .map(|wl| (wl, f64::from(px), f64::from(py)))
    }
}

/// Embedded headless Wayland compositor hosting an unmodified browser.
pub struct WaylandCompositor {
    display: Display<CompositorState>,
    socket: ListeningSocket,
    socket_name: String,
    state: CompositorState,
}

impl WaylandCompositor {
    pub fn new(width_px: u32, height_px: u32) -> Result<Self> {
        let display: Display<CompositorState> =
            Display::new().context("failed to initialize Wayland display")?;
        let dh = display.handle();

        let (socket, socket_name) = bind_private_socket()?;

        dh.create_global::<CompositorState, WlCompositor, _>(5, ());
        dh.create_global::<CompositorState, WlSubcompositor, _>(1, ());
        dh.create_global::<CompositorState, WlShm, _>(1, ());
        dh.create_global::<CompositorState, WlOutput, _>(3, ());
        dh.create_global::<CompositorState, WlSeat, _>(7, ());
        dh.create_global::<CompositorState, WlDataDeviceManager, _>(3, ());
        dh.create_global::<CompositorState, XdgWmBase, _>(3, ());

        let state = CompositorState::new(width_px, height_px)?;
        Ok(Self {
            display,
            socket,
            socket_name,
            state,
        })
    }

    pub fn socket_name(&self) -> &str {
        &self.socket_name
    }

    pub fn listening_fd(&self) -> RawFd {
        self.socket.as_raw_fd()
    }

    pub fn display_fd(&self) -> RawFd {
        self.display.as_fd().as_raw_fd()
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.state.width_px, self.state.height_px)
    }

    pub fn accept_and_dispatch(&mut self) -> Result<()> {
        while let Ok(Some(stream)) = self.socket.accept() {
            self.display
                .handle()
                .insert_client(stream, Arc::new(DefaultClientData))?;
        }
        let _ = self.display.dispatch_clients(&mut self.state);
        let _ = self.display.flush_clients();
        Ok(())
    }

    pub fn composite_if_dirty(&mut self) -> Option<&[u8]> {
        self.state.composite_if_dirty()
    }

    pub fn fire_frame_callbacks(&mut self) {
        if self.state.frame_callbacks.is_empty() {
            return;
        }
        let time = self.state.elapsed_ms();
        let cbs = std::mem::take(&mut self.state.frame_callbacks);
        for cb in cbs {
            cb.done(time);
        }
        let _ = self.display.flush_clients();
    }

    pub fn resize(&mut self, width_px: u32, height_px: u32) {
        self.state.width_px = width_px.max(1);
        self.state.height_px = height_px.max(1);
        self.state.dirty = true;

        for out in &self.state.outputs {
            out.mode(
                wl_output::Mode::Current | wl_output::Mode::Preferred,
                self.state.width_px as i32,
                self.state.height_px as i32,
                60_000,
            );
            if out.version() >= 2 {
                out.done();
            }
        }
        let tls = self.state.toplevel_order.clone();
        for tl_id in tls {
            self.state.send_toplevel_configure(&tl_id);
        }
        let _ = self.display.flush_clients();
    }

    pub fn send_mouse(&mut self, ev: MouseEvent) {
        let Some((target, lx, ly)) = self.state.hit_test_surface(ev.x, ev.y) else {
            return;
        };
        let time = self.state.elapsed_ms();
        self.state.ensure_pointer_focus(&target, lx, ly);

        match ev.kind {
            MouseEventKind::Move(_) => {
                for p in &self.state.pointers {
                    if p.id().same_client_as(&target) {
                        p.motion(time, lx, ly);
                        if p.version() >= 5 {
                            p.frame();
                        }
                    }
                }
            }
            MouseEventKind::Press(btn) => {
                if let Some(code) = linux_mouse_button(btn) {
                    if let Some(tl) = self.state.active_toplevel_wl() {
                        self.state.ensure_keyboard_focus(&tl);
                    }
                    let serial = self.state.next_serial();
                    for p in &self.state.pointers {
                        if p.id().same_client_as(&target) {
                            p.motion(time, lx, ly);
                            p.button(serial, time, code, ButtonState::Pressed);
                            if p.version() >= 5 {
                                p.frame();
                            }
                        }
                    }
                }
            }
            MouseEventKind::Release(btn) => {
                if let Some(code) = linux_mouse_button(btn) {
                    let serial = self.state.next_serial();
                    for p in &self.state.pointers {
                        if p.id().same_client_as(&target) {
                            p.motion(time, lx, ly);
                            p.button(serial, time, code, ButtonState::Released);
                            if p.version() >= 5 {
                                p.frame();
                            }
                        }
                    }
                }
            }
            MouseEventKind::WheelUp | MouseEventKind::WheelDown => {
                let (val, discrete) = if matches!(ev.kind, MouseEventKind::WheelUp) {
                    (-15.0, -1)
                } else {
                    (15.0, 1)
                };
                for p in &self.state.pointers {
                    if p.id().same_client_as(&target) {
                        if p.version() >= 5 {
                            p.axis_source(AxisSource::Wheel);
                            p.axis_discrete(Axis::VerticalScroll, discrete);
                        }
                        p.axis(time, Axis::VerticalScroll, val);
                        if p.version() >= 5 {
                            p.frame();
                        }
                    }
                }
            }
        }
        let _ = self.display.flush_clients();
    }

    pub fn send_key(&mut self, ev: KeyEvent) {
        let Some((keycode, mods)) = xkb::key_event_to_evdev(&ev) else {
            return;
        };
        let Some(tl) = self.state.active_toplevel_wl() else {
            return;
        };
        self.state.ensure_keyboard_focus(&tl);
        let time = self.state.elapsed_ms();

        if mods != self.state.active_mods {
            let serial = self.state.next_serial();
            for k in &self.state.keyboards {
                if k.id().same_client_as(&tl) {
                    k.modifiers(serial, mods, 0, 0, 0);
                }
            }
            self.state.active_mods = mods;
        }

        let serial_down = self.state.next_serial();
        for k in &self.state.keyboards {
            if k.id().same_client_as(&tl) {
                k.key(serial_down, time, keycode, KeyState::Pressed);
            }
        }
        let serial_up = self.state.next_serial();
        for k in &self.state.keyboards {
            if k.id().same_client_as(&tl) {
                k.key(serial_up, time, keycode, KeyState::Released);
            }
        }

        if mods != 0 {
            let serial_rel = self.state.next_serial();
            for k in &self.state.keyboards {
                if k.id().same_client_as(&tl) {
                    k.modifiers(serial_rel, 0, 0, 0, 0);
                }
            }
            self.state.active_mods = 0;
        }
        let _ = self.display.flush_clients();
    }
}

fn bind_private_socket() -> Result<(ListeningSocket, String)> {
    if std::env::var_os("XDG_RUNTIME_DIR").is_some_and(|v| {
        let p = std::path::Path::new(&v);
        p.is_absolute() && p.exists()
    }) {
        if let Ok(socket) = ListeningSocket::bind_auto("tbrowser", 0..1000) {
            if let Some(name) = socket.socket_name().map(|n| n.to_string_lossy().into_owned()) {
                return Ok((socket, name));
            }
        }
    }

    let path = std::env::temp_dir().join(format!("tbrowser-wl-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let socket = ListeningSocket::bind_absolute(path.clone())
        .with_context(|| format!("failed to bind fallback Wayland socket {}", path.display()))?;
    Ok((socket, path.to_string_lossy().into_owned()))
}

fn linux_mouse_button(btn: MouseButton) -> Option<u32> {
    match btn {
        MouseButton::Left => Some(0x110),   // BTN_LEFT
        MouseButton::Right => Some(0x111),  // BTN_RIGHT
        MouseButton::Middle => Some(0x112), // BTN_MIDDLE
        MouseButton::None => None,
    }
}

// --- Pure pixel helpers (unit-tested) ---

pub fn convert_bgra_slice_to_rgba(
    src: &[u8],
    dst: &mut [u8],
    width: usize,
    height: usize,
    stride: usize,
    force_opaque: bool,
) {
    for y in 0..height {
        let src_row = &src[y * stride..y * stride + width * 4];
        let dst_row = &mut dst[y * width * 4..(y + 1) * width * 4];
        for (sp, dp) in src_row
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
        {
            dp[0] = sp[2]; // R
            dp[1] = sp[1]; // G
            dp[2] = sp[0]; // B
            dp[3] = if force_opaque { 0xff } else { sp[3] };
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn blit_premultiplied_rgba(
    dst: &mut [u8],
    dst_w: u32,
    dst_h: u32,
    src: &[u8],
    src_w: u32,
    src_h: u32,
    origin_x: i32,
    origin_y: i32,
) {
    let dw = dst_w as i32;
    let dh = dst_h as i32;
    let sw = src_w as i32;
    let sh = src_h as i32;

    let x0 = origin_x.max(0);
    let y0 = origin_y.max(0);
    let x1 = (origin_x + sw).min(dw);
    let y1 = (origin_y + sh).min(dh);
    if x0 >= x1 || y0 >= y1 {
        return;
    }

    for dy in y0..y1 {
        let sy = (dy - origin_y) as usize;
        for dx in x0..x1 {
            let sx = (dx - origin_x) as usize;
            let si = (sy * src_w as usize + sx) * 4;
            let di = (dy as usize * dst_w as usize + dx as usize) * 4;
            let sa = u32::from(src[si + 3]);
            if sa == 255 {
                dst[di..di + 4].copy_from_slice(&src[si..si + 4]);
            } else if sa > 0 {
                let inv = 255 - sa;
                dst[di] = src[si].saturating_add(((u32::from(dst[di]) * inv + 127) / 255) as u8);
                dst[di + 1] =
                    src[si + 1].saturating_add(((u32::from(dst[di + 1]) * inv + 127) / 255) as u8);
                dst[di + 2] =
                    src[si + 2].saturating_add(((u32::from(dst[di + 2]) * inv + 127) / 255) as u8);
                dst[di + 3] = 255;
            }
        }
    }
}

pub fn clamp_popup_rect(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    viewport_w: u32,
    viewport_h: u32,
) -> (i32, i32, i32, i32) {
    let vw = viewport_w as i32;
    let vh = viewport_h as i32;
    let cw = w.max(1).min(vw.max(1));
    let ch = h.max(1).min(vh.max(1));
    let cx = x.clamp(0, (vw - cw).max(0));
    let cy = y.clamp(0, (vh - ch).max(0));
    (cx, cy, cw, ch)
}

// --- Wayland GlobalDispatch & Dispatch implementations ---

impl GlobalDispatch<WlCompositor, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WlCompositor>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WlCompositor, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WlCompositor,
        request: wl_compositor::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_compositor::Request::CreateSurface { id } => {
                let surf = data_init.init(id, ());
                let oid = surf.id();
                state.surfaces.insert(
                    oid,
                    SurfaceData {
                        resource: Some(surf),
                        ..SurfaceData::default()
                    },
                );
            }
            wl_compositor::Request::CreateRegion { id } => {
                data_init.init(id, ());
            }
            _ => {}
        }
    }
}

impl Dispatch<WlRegion, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WlRegion,
        _request: wl_region::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<WlCallback, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WlCallback,
        _request: wl_callback::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<WlSurface, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WlSurface,
        request: wl_surface::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let oid = resource.id();
        match request {
            wl_surface::Request::Attach { buffer, .. } => {
                if let Some(s) = state.surfaces.get_mut(&oid) {
                    s.pending.buffer = Some(buffer.map(|b| b.id()));
                }
            }
            wl_surface::Request::Frame { callback } => {
                let cb = data_init.init(callback, ());
                if let Some(s) = state.surfaces.get_mut(&oid) {
                    s.pending.callbacks.push(cb);
                }
            }
            wl_surface::Request::Commit => {
                state.commit_surface(&oid);
            }
            wl_surface::Request::Destroy => {
                state.surfaces.remove(&oid);
                if state.pointer_focus.as_ref() == Some(&oid) {
                    state.pointer_focus = None;
                }
                if state.keyboard_focus.as_ref() == Some(&oid) {
                    state.keyboard_focus = None;
                }
                state.dirty = true;
            }
            _ => {}
        }
    }
}

impl GlobalDispatch<WlSubcompositor, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WlSubcompositor>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WlSubcompositor, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WlSubcompositor,
        request: wl_subcompositor::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wl_subcompositor::Request::GetSubsurface { id, surface, parent } = request {
            let sid = surface.id();
            let pid = parent.id();
            data_init.init(id, sid.clone());
            state.subsurfaces.insert(
                sid.clone(),
                SubsurfaceData {
                    parent_id: pid.clone(),
                    x: 0,
                    y: 0,
                },
            );
            if let Some(ps) = state.surfaces.get_mut(&pid) {
                if !ps.children_above.contains(&sid) {
                    ps.children_above.push(sid);
                }
            }
        }
    }
}

impl Dispatch<WlSubsurface, ObjectId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WlSubsurface,
        request: wl_subsurface::Request,
        surf_id: &ObjectId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_subsurface::Request::SetPosition { x, y } => {
                if let Some(sub) = state.subsurfaces.get_mut(surf_id) {
                    sub.x = x;
                    sub.y = y;
                    state.dirty = true;
                }
            }
            wl_subsurface::Request::PlaceAbove { sibling } => {
                let sib_id = sibling.id();
                if let Some(parent_id) = state.subsurfaces.get(surf_id).map(|s| s.parent_id.clone())
                {
                    if let Some(ps) = state.surfaces.get_mut(&parent_id) {
                        ps.children_below.retain(|id| id != surf_id);
                        ps.children_above.retain(|id| id != surf_id);
                        if sib_id == parent_id {
                            ps.children_above.insert(0, surf_id.clone());
                        } else if let Some(pos) = ps.children_above.iter().position(|id| id == &sib_id)
                        {
                            ps.children_above.insert(pos + 1, surf_id.clone());
                        } else {
                            ps.children_above.push(surf_id.clone());
                        }
                        state.dirty = true;
                    }
                }
            }
            wl_subsurface::Request::PlaceBelow { sibling } => {
                let sib_id = sibling.id();
                if let Some(parent_id) = state.subsurfaces.get(surf_id).map(|s| s.parent_id.clone())
                {
                    if let Some(ps) = state.surfaces.get_mut(&parent_id) {
                        ps.children_below.retain(|id| id != surf_id);
                        ps.children_above.retain(|id| id != surf_id);
                        if sib_id == parent_id {
                            ps.children_below.push(surf_id.clone());
                        } else if let Some(pos) = ps.children_below.iter().position(|id| id == &sib_id)
                        {
                            ps.children_below.insert(pos, surf_id.clone());
                        } else {
                            ps.children_below.insert(0, surf_id.clone());
                        }
                        state.dirty = true;
                    }
                }
            }
            wl_subsurface::Request::Destroy => {
                if let Some(sub) = state.subsurfaces.remove(surf_id) {
                    if let Some(ps) = state.surfaces.get_mut(&sub.parent_id) {
                        ps.children_below.retain(|id| id != surf_id);
                        ps.children_above.retain(|id| id != surf_id);
                    }
                    state.dirty = true;
                }
            }
            _ => {}
        }
    }
}

impl GlobalDispatch<WlShm, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WlShm>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let shm = data_init.init(resource, ());
        shm.format(Format::Argb8888);
        shm.format(Format::Xrgb8888);
    }
}

impl Dispatch<WlShm, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WlShm,
        request: wl_shm::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wl_shm::Request::CreatePool { id, fd, size } = request {
            let pool_res = data_init.init(id, ());
            if size >= 0 {
                if let Ok(pool) = ShmPool::new(fd, size as usize) {
                    state.pools.insert(pool_res.id(), Arc::new(Mutex::new(pool)));
                }
            }
        }
    }
}

impl Dispatch<WlShmPool, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WlShmPool,
        request: wl_shm_pool::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let pool_id = resource.id();
        match request {
            wl_shm_pool::Request::CreateBuffer {
                id,
                offset,
                width,
                height,
                stride,
                format,
            } => {
                let Some(pool) = state.pools.get(&pool_id).cloned() else {
                    data_init.init(id, ());
                    return;
                };
                let buf_res = data_init.init(id, ());
                let fmt = match format {
                    WEnum::Value(f) => f,
                    WEnum::Unknown(_) => Format::Xrgb8888,
                };
                state.buffers.insert(
                    buf_res.id(),
                    ShmBuffer {
                        resource: buf_res,
                        pool,
                        offset,
                        width,
                        height,
                        stride,
                        format: fmt,
                    },
                );
            }
            wl_shm_pool::Request::Resize { size } => {
                if size > 0 {
                    if let Some(pool) = state.pools.get(&pool_id) {
                        if let Ok(mut guard) = pool.lock() {
                            guard.resize(size as usize);
                        }
                    }
                }
            }
            wl_shm_pool::Request::Destroy => {
                state.pools.remove(&pool_id);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlBuffer, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WlBuffer,
        request: wl_buffer::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, wl_buffer::Request::Destroy) {
            state.buffers.remove(&resource.id());
        }
    }
}

impl GlobalDispatch<WlOutput, ()> for CompositorState {
    fn bind(
        state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WlOutput>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let out = data_init.init(resource, ());
        out.geometry(
            0,
            0,
            0,
            0,
            Subpixel::Unknown,
            "Tbrowser".to_string(),
            "Wayland-KGP".to_string(),
            Transform::Normal,
        );
        out.mode(
            wl_output::Mode::Current | wl_output::Mode::Preferred,
            state.width_px as i32,
            state.height_px as i32,
            60_000,
        );
        if out.version() >= 2 {
            out.scale(1);
            out.done();
        }
        state.outputs.push(out);
    }
}

impl Dispatch<WlOutput, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WlOutput,
        _request: wl_output::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl GlobalDispatch<WlSeat, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WlSeat>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let seat = data_init.init(resource, ());
        seat.capabilities(Capability::Pointer | Capability::Keyboard);
        if seat.version() >= 2 {
            seat.name("seat0".to_string());
        }
    }
}

impl Dispatch<WlSeat, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WlSeat,
        request: wl_seat::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_seat::Request::GetPointer { id } => {
                let p = data_init.init(id, ());
                state.pointers.push(p);
            }
            wl_seat::Request::GetKeyboard { id } => {
                let k = data_init.init(id, ());
                if let Ok((fd, size)) = xkb::create_keymap_memfd(&state.keymap_string) {
                    k.keymap(KeymapFormat::XkbV1, fd.as_fd(), size);
                }
                if k.version() >= 4 {
                    k.repeat_info(25, 400);
                }
                state.keyboards.push(k);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlPointer, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WlPointer,
        request: wl_pointer::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, wl_pointer::Request::Release) {
            state.pointers.retain(|p| p.id() != resource.id());
        }
    }
}

impl Dispatch<WlKeyboard, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WlKeyboard,
        request: wl_keyboard::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, wl_keyboard::Request::Release) {
            state.keyboards.retain(|k| k.id() != resource.id());
        }
    }
}

impl GlobalDispatch<WlDataDeviceManager, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WlDataDeviceManager>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WlDataDeviceManager, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WlDataDeviceManager,
        request: wl_data_device_manager::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_data_device_manager::Request::CreateDataSource { id } => {
                data_init.init(id, ());
            }
            wl_data_device_manager::Request::GetDataDevice { id, .. } => {
                data_init.init(id, ());
            }
            _ => {}
        }
    }
}

impl Dispatch<WlDataDevice, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WlDataDevice,
        _request: wl_data_device::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<WlDataSource, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WlDataSource,
        _request: wl_data_source::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl GlobalDispatch<XdgWmBase, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<XdgWmBase>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<XdgWmBase, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &XdgWmBase,
        request: xdg_wm_base::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_wm_base::Request::CreatePositioner { id } => {
                let p = data_init.init(id, ());
                state.positioners.insert(p.id(), PositionerData::default());
            }
            xdg_wm_base::Request::GetXdgSurface { id, surface } => {
                let wl_id = surface.id();
                let xs = data_init.init(id, ());
                let xs_id = xs.id();
                state.wl_to_xdg.insert(wl_id.clone(), xs_id.clone());
                state.xdg_surfaces.insert(
                    xs_id,
                    XdgSurfaceData {
                        resource: xs,
                        wl_surface_id: wl_id,
                        initial_configure_sent: false,
                    },
                );
            }
            _ => {}
        }
    }
}

impl Dispatch<XdgPositioner, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &XdgPositioner,
        request: xdg_positioner::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let Some(pos) = state.positioners.get_mut(&resource.id()) else {
            return;
        };
        match request {
            xdg_positioner::Request::SetSize { width, height } => {
                pos.width = width;
                pos.height = height;
            }
            xdg_positioner::Request::SetAnchorRect {
                x,
                y,
                width,
                height,
            } => {
                pos.anchor_x = x;
                pos.anchor_y = y;
                pos.anchor_w = width;
                pos.anchor_h = height;
            }
            xdg_positioner::Request::SetOffset { x, y } => {
                pos.offset_x = x;
                pos.offset_y = y;
            }
            xdg_positioner::Request::Destroy => {
                state.positioners.remove(&resource.id());
            }
            _ => {}
        }
    }
}

impl Dispatch<XdgSurface, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &XdgSurface,
        request: xdg_surface::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let xs_id = resource.id();
        match request {
            xdg_surface::Request::GetToplevel { id } => {
                let Some(wl_id) = state.xdg_surfaces.get(&xs_id).map(|x| x.wl_surface_id.clone())
                else {
                    return;
                };
                let tl = data_init.init(id, ());
                let tl_id = tl.id();
                state.toplevels.insert(
                    tl_id.clone(),
                    ToplevelData {
                        resource: tl,
                        xdg_surface_id: xs_id,
                        wl_surface_id: wl_id,
                    },
                );
                state.toplevel_order.push(tl_id);
                state.dirty = true;
            }
            xdg_surface::Request::GetPopup {
                id,
                parent,
                positioner,
            } => {
                let Some(wl_id) = state.xdg_surfaces.get(&xs_id).map(|x| x.wl_surface_id.clone())
                else {
                    return;
                };
                let pos_data = state
                    .positioners
                    .get(&positioner.id())
                    .copied()
                    .unwrap_or_default();
                let (x, y, w, h) = pos_data.compute_rect(state.width_px, state.height_px);
                let parent_wl = parent.and_then(|ps| {
                    state
                        .xdg_surfaces
                        .get(&ps.id())
                        .map(|x| x.wl_surface_id.clone())
                });
                let popup = data_init.init(id, ());
                let p_id = popup.id();
                state.popups.insert(
                    p_id.clone(),
                    PopupData {
                        resource: popup,
                        xdg_surface_id: xs_id,
                        wl_surface_id: wl_id,
                        parent_wl_surface_id: parent_wl,
                        x,
                        y,
                        w,
                        h,
                    },
                );
                state.popup_order.push(p_id);
                state.dirty = true;
            }
            xdg_surface::Request::Destroy => {
                if let Some(xs) = state.xdg_surfaces.remove(&xs_id) {
                    state.wl_to_xdg.remove(&xs.wl_surface_id);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<XdgToplevel, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &XdgToplevel,
        request: xdg_toplevel::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, xdg_toplevel::Request::Destroy) {
            let id = resource.id();
            state.toplevels.remove(&id);
            state.toplevel_order.retain(|x| x != &id);
            state.dirty = true;
        }
    }
}

impl Dispatch<XdgPopup, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &XdgPopup,
        request: xdg_popup::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_popup::Request::Reposition { positioner, token } => {
                let id = resource.id();
                let pos_data = state
                    .positioners
                    .get(&positioner.id())
                    .copied()
                    .unwrap_or_default();
                let (x, y, w, h) = pos_data.compute_rect(state.width_px, state.height_px);
                if let Some(p) = state.popups.get_mut(&id) {
                    p.x = x;
                    p.y = y;
                    p.w = w;
                    p.h = h;
                    if p.resource.version() >= 3 {
                        p.resource.repositioned(token);
                    }
                    state.send_popup_configure(&id);
                    state.dirty = true;
                }
            }
            xdg_popup::Request::Destroy => {
                let id = resource.id();
                let removed = state.popups.remove(&id);
                state.popup_order.retain(|x| x != &id);
                if let Some(p) = removed {
                    let _ = p.parent_wl_surface_id;
                }
                state.dirty = true;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_bgra_and_bgrx_to_rgba() {
        // B=0x11, G=0x22, R=0x33, A=0x44
        let src = [0x11, 0x22, 0x33, 0x44, 0, 0, 0, 0];
        let mut dst = [0u8; 4];
        convert_bgra_slice_to_rgba(&src, &mut dst, 1, 1, 8, false);
        assert_eq!(dst, [0x33, 0x22, 0x11, 0x44]);

        convert_bgra_slice_to_rgba(&src, &mut dst, 1, 1, 8, true);
        assert_eq!(dst, [0x33, 0x22, 0x11, 0xff]);
    }

    #[test]
    fn composites_popup_with_alpha_over_toplevel() {
        let mut canvas = vec![0u8; 4 * 4 * 4];
        for px in canvas.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&[0, 0, 200, 255]);
        }
        // 2x2 semi-transparent red popup (premultiplied: r=128, a=128) at (1, 1)
        let popup = [128, 0, 0, 128].repeat(4);
        blit_premultiplied_rgba(&mut canvas, 4, 4, &popup, 2, 2, 1, 1);

        // Corner untouched
        assert_eq!(&canvas[0..4], &[0, 0, 200, 255]);
        // Center blended
        let idx = (4 + 1) * 4;
        assert_eq!(canvas[idx], 128);
        assert!(canvas[idx + 2] > 90 && canvas[idx + 2] < 110);
        assert_eq!(canvas[idx + 3], 255);
    }

    #[test]
    fn clamps_popup_rect_to_viewport() {
        assert_eq!(clamp_popup_rect(750, 580, 100, 50, 800, 600), (700, 550, 100, 50));
        assert_eq!(clamp_popup_rect(-10, -5, 900, 700, 800, 600), (0, 0, 800, 600));
    }
}
