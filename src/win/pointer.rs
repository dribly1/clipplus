//! The mouse cursor. We draw it into the clip ourselves instead of asking Windows' capture to: with
//! that on, people report the real cursor vanishing from the screen or missing from the recording.
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Pixels are BGRA. `normal` is premultiplied and drawn over the frame; `invert` flips what's below
/// it, which is how the classic text cursor stays visible on any background.
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub size: (u32, u32),
    pub hot: (i32, i32),
    pub normal: Vec<u8>,
    pub invert: Option<Vec<u8>>,
}

/// Which cursor, and where its top-left corner minus hotspot goes, in game pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pointer {
    pub id: isize,
    pub at: (i32, i32),
}

/// The cursor over the game right now, or None while the game hides it (normal gameplay).
pub fn sample(game: HWND) -> Option<Pointer> {
    unsafe {
        let mut i = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
        GetCursorInfo(&mut i).ok()?;
        if i.flags.0 & CURSOR_SHOWING.0 == 0 || i.hCursor.is_invalid() || GetForegroundWindow() != game {
            return None;
        }
        let mut origin = POINT::default();
        let mut client = RECT::default();
        if !ClientToScreen(game, &mut origin).as_bool() {
            return None;
        }
        GetClientRect(game, &mut client).ok()?;
        let at = (i.ptScreenPos.x - origin.x, i.ptScreenPos.y - origin.y);
        let inside = (0..client.right).contains(&at.0) && (0..client.bottom).contains(&at.1);
        inside.then_some(Pointer { id: i.hCursor.0 as isize, at })
    }
}

unsafe fn pixels(bmp: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    let mut b = BITMAP::default();
    if GetObjectW(bmp.into(), size_of::<BITMAP>() as i32, Some(&mut b as *mut _ as _)) == 0 {
        return None;
    }
    let (w, h) = (b.bmWidth, b.bmHeight);
    if !(1..=512).contains(&w) || !(1..=1024).contains(&h) {
        return None;
    }
    let mut info = BITMAPINFO::default();
    info.bmiHeader = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() };
    let mut px = vec![0u8; (w * h * 4) as usize];
    let dc = GetDC(None);
    let rows = GetDIBits(dc, bmp, 0, h as u32, Some(px.as_mut_ptr() as _), &mut info, DIB_RGB_COLORS);
    ReleaseDC(None, dc);
    (rows == h).then_some((w as u32, h as u32, px))
}

/// Read a cursor's picture. Animated cursors give their first frame.
pub fn image(id: isize) -> Option<Image> {
    unsafe {
        let mut i = ICONINFO::default();
        // The game may swap cursors at any moment, so work on our own copy.
        let copy = CopyIcon(HICON(id as _)).ok()?;
        let ok = GetIconInfo(copy, &mut i).is_ok();
        let _ = DestroyIcon(copy);
        if !ok {
            return None;
        }
        let color = (!i.hbmColor.is_invalid()).then(|| pixels(i.hbmColor));
        let mask = pixels(i.hbmMask);
        let _ = DeleteObject(i.hbmColor.into());
        let _ = DeleteObject(i.hbmMask.into());
        combine(color, mask?, (i.xHotspot as i32, i.yHotspot as i32))
    }
}

type Px = (u32, u32, Vec<u8>);

fn combine(color: Option<Option<Px>>, mask: Px, hot: (i32, i32)) -> Option<Image> {
    let (w, mh, m) = mask;
    let (h, xor) = match &color {
        Some(c) => {
            let c = c.as_ref()?;
            if (c.0, c.1) != (w, mh) {
                return None;
            }
            (mh, &c.2[..])
        }
        // Black and white cursors stack the two masks in one bitmap.
        None => (mh / 2, &m[(w * (mh / 2) * 4) as usize..]),
    };
    let n = (w * h * 4) as usize;
    let mut normal = vec![0u8; n];
    let mut invert = vec![0u8; n];
    let has_alpha = color.is_some() && xor.chunks_exact(4).any(|p| p[3] != 0);
    for o in (0..n).step_by(4) {
        let p = &xor[o..o + 4];
        if has_alpha {
            for c in 0..3 {
                normal[o + c] = (p[c] as u32 * p[3] as u32 / 255) as u8;
            }
            normal[o + 3] = p[3];
        } else if m[o] == 0 {
            normal[o..o + 3].copy_from_slice(&p[..3]);
            normal[o + 3] = 255;
        } else {
            invert[o..o + 3].copy_from_slice(&p[..3]);
        }
    }
    let invert = invert.iter().any(|b| *b != 0).then_some(invert);
    Some(Image { size: (w, h), hot, normal, invert })
}

/// A 32x32 test cursor: black, white / see-through, inverting quarters. Hotspot in the corner.
pub fn test_cursor() -> isize {
    let (mut and, mut xor) = ([0u8; 128], [0u8; 128]);
    for y in 0..32 {
        for b in 0..4 {
            let (right, low) = (b >= 2, y >= 16);
            and[y * 4 + b] = if low { 0xFF } else { 0 };
            xor[y * 4 + b] = if right { 0xFF } else { 0 };
        }
    }
    unsafe { CreateCursor(None, 0, 0, 32, 32, and.as_ptr() as _, xor.as_ptr() as _).map_or(0, |c| c.0 as isize) }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn at(v: &[u8], x: usize, y: usize) -> [u8; 4] {
        v[(y * 32 + x) * 4..][..4].try_into().unwrap()
    }

    #[test]
    fn black_and_white_cursor() {
        let i = image(test_cursor()).unwrap();
        assert_eq!((i.size, i.hot), ((32, 32), (0, 0)));
        assert_eq!(at(&i.normal, 4, 4), [0, 0, 0, 255]);
        assert_eq!(at(&i.normal, 20, 4), [255; 4]);
        assert_eq!(at(&i.normal, 4, 20), [0; 4]);
        assert_eq!(at(&i.normal, 20, 20), [0; 4]);
        let v = i.invert.unwrap();
        assert_eq!(at(&v, 20, 20)[..3], [255; 3]);
        assert_eq!(at(&v, 4, 20)[..3], [0; 3]);
    }

    #[test]
    fn see_through_colour_is_premultiplied() {
        let c = (1, 1, vec![200, 100, 50, 128]);
        let i = combine(Some(Some(c)), (1, 1, vec![0; 4]), (0, 0)).unwrap();
        assert_eq!(i.normal, [100, 50, 25, 128]);
        assert_eq!(i.invert, None);
    }

    #[test]
    fn system_cursors_have_a_picture() {
        for id in [IDC_ARROW, IDC_IBEAM, IDC_HAND] {
            let i = unsafe { image(LoadCursorW(None, id).unwrap().0 as isize) }.unwrap();
            assert!(i.normal.iter().any(|b| *b != 0) || i.invert.is_some());
        }
        assert_eq!(image(0x7fff_1234), None);
    }
}
