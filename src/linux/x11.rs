//! The screens of an X11 desktop, read directly where no ScreenCast portal is available
//! (Cinnamon, MATE and Xfce, as on Linux Mint). Each monitor is listed with RandR and copied
//! through shared memory (MIT-SHM), with the pointer drawn in from XFixes.

use x11rb::connection::Connection;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::shm::ConnectionExt as _;
use x11rb::protocol::xfixes::ConnectionExt as _;
use x11rb::protocol::xproto::{ConnectionExt as _, ImageFormat, ImageOrder, Window};
use x11rb::rust_connection::RustConnection;

use crate::i18n::tr;

/// A monitor: where it is on the X screen, its size in pixels and its output's name ("eDP-1").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Monitor {
    /// The atom of its name, which stays while the X server runs, whatever the others do.
    pub id: u32,
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
    pub name: String,
}

/// Whether this is an X11 session. Under Wayland an X11 app sees only other X11 apps, so the
/// screen cannot be read there.
pub fn session() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_some_and(|d| !d.is_empty())
}

/// The monitors, the primary one first; none outside an X11 session or if it cannot be reached.
pub fn monitors() -> Vec<Monitor> {
    if !session() {
        return Vec::new();
    }
    x11rb::connect(None).ok().map(|(conn, screen)| list(&conn, conn.setup().roots[screen].root)).unwrap_or_default()
}

fn unavailable() -> String {
    tr!("esta fuente no está disponible", "this source is not available").to_owned()
}

fn list(conn: &RustConnection, root: Window) -> Vec<Monitor> {
    let screen = conn.setup().roots.iter().find(|s| s.root == root);
    // Without RandR (an old or minimal X server) the whole screen is one monitor.
    let whole = || screen.map(|s| Monitor { id: 0, x: 0, y: 0, width: s.width_in_pixels, height: s.height_in_pixels, name: String::new() });
    let Some(reply) = conn.randr_get_monitors(root, true).ok().and_then(|c| c.reply().ok()) else {
        return whole().into_iter().collect();
    };
    let mut monitors: Vec<(bool, Monitor)> = reply
        .monitors
        .iter()
        .filter(|m| m.width > 0 && m.height > 0)
        .map(|m| {
            let name = conn.get_atom_name(m.name).ok().and_then(|c| c.reply().ok()).map(|r| String::from_utf8_lossy(&r.name).into_owned());
            (m.primary, Monitor { id: m.name, x: m.x, y: m.y, width: m.width, height: m.height, name: name.unwrap_or_default() })
        })
        .collect();
    if monitors.is_empty() {
        return whole().into_iter().collect();
    }
    // Stable: the others keep the server's order.
    monitors.sort_by_key(|(primary, _)| !primary);
    monitors.into_iter().map(|(_, m)| m).collect()
}

/// Copies one monitor's pictures.
pub struct Grabber {
    conn: RustConnection,
    root: Window,
    monitor: Monitor,
    /// Red in the low byte of each pixel (RGBx) rather than blue (BGRx).
    red_first: bool,
    /// Where the server puts the pictures; without it (a remote X server) they come over the
    /// connection, which is slower.
    shm: Option<Shm>,
    cursor: bool,
}

/// A shared memory segment attached to the X server.
struct Shm {
    seg: u32,
    addr: *mut u8,
    size: usize,
}

impl Grabber {
    /// For the monitor whose `id` this is, with the pointer drawn in or not.
    pub fn new(id: u32, cursor: bool) -> Result<Self, String> {
        let (conn, screen) = x11rb::connect(None).map_err(|e| e.to_string())?;
        let setup = conn.setup();
        let root = &setup.roots[screen];
        // 24-bit colour in 32-bit pixels, the low byte first, is what every desktop uses; the
        // root window's visual says whether red or blue comes first.
        let bits = setup.pixmap_formats.iter().find(|f| f.depth == root.root_depth).map(|f| f.bits_per_pixel);
        let visual = root.allowed_depths.iter().flat_map(|d| &d.visuals).find(|v| v.visual_id == root.root_visual);
        let red_first = match visual.map(|v| (v.red_mask, v.green_mask, v.blue_mask)) {
            Some((0xff_0000, 0xff00, 0xff)) => false,
            Some((0xff, 0xff00, 0xff_0000)) => true,
            _ => return Err(tr!("los colores de esta pantalla no son compatibles", "this screen's colours are not supported").to_owned()),
        };
        if bits != Some(32) || setup.image_byte_order != ImageOrder::LSB_FIRST {
            return Err(tr!("los colores de esta pantalla no son compatibles", "this screen's colours are not supported").to_owned());
        }
        let root = root.root;
        let monitor = list(&conn, root).into_iter().find(|m| m.id == id).ok_or_else(unavailable)?;
        let mut grabber = Self { conn, root, monitor, red_first, shm: None, cursor: false };
        grabber.shm = grabber.attach_shm();
        grabber.cursor = cursor && grabber.conn.xfixes_query_version(4, 0).ok().and_then(|c| c.reply().ok()).is_some();
        Ok(grabber)
    }

    /// Reads the monitor from where it is now: its resolution, or the place of the monitors, may
    /// have changed. An error if it is not there.
    pub fn follow(&mut self) -> Result<(), String> {
        let now = list(&self.conn, self.root).into_iter().find(|m| m.id == self.monitor.id).ok_or_else(unavailable)?;
        let resized = (now.width, now.height) != (self.monitor.width, self.monitor.height);
        self.monitor = now;
        if resized {
            self.detach_shm();
            self.shm = self.attach_shm();
        }
        Ok(())
    }

    pub fn size(&self) -> (u32, u32) {
        (self.monitor.width.into(), self.monitor.height.into())
    }

    pub fn red_first(&self) -> bool {
        self.red_first
    }

    /// A shared memory segment for one picture, attached to the server; None where it cannot
    /// be (a remote server, or no MIT-SHM).
    fn attach_shm(&self) -> Option<Shm> {
        self.conn.shm_query_version().ok()?.reply().ok()?;
        let size = self.monitor.width as usize * self.monitor.height as usize * 4;
        let id = unsafe { libc::shmget(libc::IPC_PRIVATE, size, libc::IPC_CREAT | 0o600) };
        if id < 0 {
            return None;
        }
        let addr = unsafe { libc::shmat(id, std::ptr::null(), 0) };
        let attached = (addr as isize != -1).then(|| -> Option<u32> {
            let seg = self.conn.generate_id().ok()?;
            self.conn.shm_attach(seg, id as u32, false).ok()?.check().ok()?;
            Some(seg)
        });
        // Freed once both sides let go of it, also if Obs Lite ends without detaching.
        unsafe { libc::shmctl(id, libc::IPC_RMID, std::ptr::null_mut()) };
        match attached {
            Some(Some(seg)) => Some(Shm { seg, addr: addr.cast(), size }),
            Some(None) => {
                unsafe { libc::shmdt(addr) };
                None
            }
            None => None,
        }
    }

    /// The monitor's picture now: rows of `width * 4` bytes, BGRx or RGBx (`red_first`).
    pub fn grab(&mut self) -> Result<Vec<u8>, String> {
        let m = &self.monitor;
        let error = |e: &dyn std::fmt::Display| tr!("no se pudo leer la pantalla: {}", "could not read the screen: {}", e);
        let mut pixels = match &self.shm {
            Some(shm) => {
                self.conn
                    .shm_get_image(self.root, m.x, m.y, m.width, m.height, !0, ImageFormat::Z_PIXMAP.into(), shm.seg, 0)
                    .map_err(|e| error(&e))?
                    .reply()
                    .map_err(|e| error(&e))?;
                // The server has written the picture by the time it replies.
                unsafe { std::slice::from_raw_parts(shm.addr, shm.size) }.to_vec()
            }
            None => {
                let reply = self.conn.get_image(ImageFormat::Z_PIXMAP, self.root, m.x, m.y, m.width, m.height, !0).map_err(|e| error(&e))?.reply().map_err(|e| error(&e))?;
                reply.data
            }
        };
        if self.cursor
            && let Ok(Ok(cursor)) = self.conn.xfixes_get_cursor_image().map(|c| c.reply())
        {
            let at = (i32::from(cursor.x) - i32::from(cursor.xhot) - i32::from(m.x), i32::from(cursor.y) - i32::from(cursor.yhot) - i32::from(m.y));
            draw_cursor(&mut pixels, self.size(), &cursor.cursor_image, (cursor.width.into(), cursor.height.into()), at, self.red_first);
        }
        Ok(pixels)
    }
}

impl Grabber {
    fn detach_shm(&mut self) {
        if let Some(shm) = self.shm.take() {
            let _ = self.conn.shm_detach(shm.seg).map(|c| c.check());
            unsafe { libc::shmdt(shm.addr.cast()) };
        }
    }
}

impl Drop for Grabber {
    fn drop(&mut self) {
        self.detach_shm();
    }
}

/// Draws the pointer, `size` pixels of premultiplied ARGB with its top left corner `at`, onto
/// `pixels`, a picture of `frame` pixels; what falls outside is left out.
fn draw_cursor(pixels: &mut [u8], frame: (u32, u32), cursor: &[u32], (w, h): (u32, u32), at: (i32, i32), red_first: bool) {
    for cy in 0..h as i32 {
        let y = at.1 + cy;
        if y < 0 || y >= frame.1 as i32 {
            continue;
        }
        for cx in 0..w as i32 {
            let x = at.0 + cx;
            let Some(&argb) = cursor.get((cy * w as i32 + cx) as usize) else { return };
            let alpha = argb >> 24;
            if x < 0 || x >= frame.0 as i32 || alpha == 0 {
                continue;
            }
            let [b, g, r] = [argb & 0xff, (argb >> 8) & 0xff, (argb >> 16) & 0xff];
            let source = if red_first { [r, g, b] } else { [b, g, r] };
            let i = (y as usize * frame.0 as usize + x as usize) * 4;
            for (dst, src) in pixels[i..i + 3].iter_mut().zip(source) {
                *dst = (src + u32::from(*dst) * (255 - alpha) / 255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pointer_is_drawn_over_the_picture_and_cut_at_its_edges() {
        // A 4×2 grey picture, BGRx.
        let mut pixels = [100u8, 100, 100, 0].repeat(8);
        // 2×2 pointer: opaque red, half-transparent white (premultiplied), clear, opaque blue.
        let cursor = [0xffff_0000, 0x8080_8080, 0, 0xff00_00ff];
        draw_cursor(&mut pixels, (4, 2), &cursor, (2, 2), (3, 0), false);
        let pixel = |x: usize, y: usize| &pixels[(y * 4 + x) * 4..(y * 4 + x) * 4 + 3];
        // Only its left column is inside the picture.
        assert_eq!(pixel(3, 0), [0, 0, 255], "red, as BGR");
        assert_eq!(pixel(3, 1), [100, 100, 100], "a clear pixel leaves the picture");
        assert_eq!(pixel(2, 0), [100, 100, 100], "outside the pointer");
        // Now only its right column is inside, on RGBx: half-transparent white over grey, then blue.
        let mut pixels = [100u8, 100, 100, 0].repeat(4);
        draw_cursor(&mut pixels, (2, 2), &cursor, (2, 2), (-1, 0), true);
        // 128 of white, and 100 of grey times what the pointer lets through (127 of 255).
        assert_eq!(&pixels[0..3], [177; 3]);
        assert_eq!(&pixels[8..11], [0, 0, 255], "blue, as RGB");
    }
}
