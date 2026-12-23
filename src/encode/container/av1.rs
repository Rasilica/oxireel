use super::*;

use rav1d::{
    include::dav1d::{
        data::Dav1dData,
        dav1d::{Dav1dContext, Dav1dSettings},
        headers::DAV1D_PIXEL_LAYOUT_I420,
        picture::Dav1dPicture,
    },
    src::lib::{
        dav1d_close, dav1d_data_create, dav1d_data_unref, dav1d_default_settings,
        dav1d_get_picture, dav1d_open, dav1d_picture_unref, dav1d_send_data,
    },
};
use std::{mem::MaybeUninit, ptr::NonNull, slice};

struct Decoder(Option<Dav1dContext>);
impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: the context came from dav1d_open and is closed exactly once.
        unsafe { dav1d_close(Some(NonNull::from(&mut self.0))) }
    }
}
struct Data(Dav1dData);
impl Drop for Data {
    fn drop(&mut self) {
        // SAFETY: this is an initialized data object, including after send_data.
        unsafe { dav1d_data_unref(Some(NonNull::from(&mut self.0))) }
    }
}
struct Picture(Dav1dPicture);
impl Drop for Picture {
    fn drop(&mut self) {
        // SAFETY: this is an initialized picture returned by get_picture.
        unsafe { dav1d_picture_unref(Some(NonNull::from(&mut self.0))) }
    }
}

fn again(code: i32) -> bool {
    // rav1d returns C errno even on Windows, where std::io expects Win32 errors.
    code == -libc::EAGAIN
}

fn copy_picture(pic: &Dav1dPicture, t: &Track) -> io::Result<Vec<u8>> {
    if pic.p.w != t.width as i32
        || pic.p.h != t.height as i32
        || pic.p.bpc != 8
        || pic.p.layout != DAV1D_PIXEL_LAYOUT_I420
    {
        return Err(bad("unsupported AV1 picture format or size"));
    }
    let (w, h) = (t.width as usize, t.height as usize);
    let len = w
        .checked_mul(h)
        .and_then(|n| n.checked_add(n / 2))
        .ok_or_else(|| bad("AV1 picture too large"))?;
    let mut frame = Vec::with_capacity(len);
    for plane in 0..3 {
        let (width, height) = if plane == 0 { (w, h) } else { (w / 2, h / 2) };
        let stride = pic.stride[usize::from(plane != 0)];
        let ptr = pic.data[plane]
            .ok_or_else(|| bad("missing AV1 plane"))?
            .cast::<u8>();
        if stride < width as isize
            || (height - 1)
                .checked_mul(stride as usize)
                .and_then(|n| n.checked_add(width))
                .is_none_or(|n| n > isize::MAX as usize)
        {
            return Err(bad("invalid AV1 plane stride"));
        }
        for row in 0..height {
            // SAFETY: rav1d owns the live picture and guarantees each plane contains
            // its advertised rows at the returned stride. Dimensions and stride were checked.
            let pixels =
                unsafe { slice::from_raw_parts(ptr.as_ptr().add(row * stride as usize), width) };
            frame.extend_from_slice(pixels);
        }
    }
    Ok(frame)
}

pub(super) fn decode(
    r: &mut (impl Read + Seek),
    t: &Track,
    mut emit: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    // Keep this bound local as well as in the caller: it also bounds rav1d's allocations.
    crate::encode::validate_dimensions(t.width, t.height)?;
    let pixels = t
        .width
        .checked_mul(t.height)
        .ok_or_else(|| bad("AV1 size overflow"))?;
    let mut settings = MaybeUninit::<Dav1dSettings>::uninit();
    // SAFETY: default_settings initializes the entire settings object.
    unsafe { dav1d_default_settings(NonNull::new_unchecked(settings.as_mut_ptr())) };
    // SAFETY: initialized by dav1d_default_settings above.
    let mut settings = unsafe { settings.assume_init() };
    settings.n_threads = 1;
    settings.max_frame_delay = 1;
    settings.frame_size_limit = pixels;
    settings.output_invisible_frames = 0;
    let mut dec = Decoder(None);
    // SAFETY: both pointers refer to initialized writable/live values; open initializes context.
    let status = unsafe {
        dav1d_open(
            Some(NonNull::from(&mut dec.0)),
            Some(NonNull::from(&mut settings)),
        )
    }
    .0;
    if status != 0 {
        return Err(bad("cannot open AV1 decoder"));
    }
    for p in &t.packets {
        let bytes = packet(r, p)?;
        let mut data = Data(Dav1dData::default());
        // SAFETY: data is writable and create allocates bytes.len() bytes owned by data.
        let dst = unsafe { dav1d_data_create(Some(NonNull::from(&mut data.0)), bytes.len()) };
        if dst.is_null() {
            return Err(io::Error::other("AV1 packet allocation failed"));
        }
        // SAFETY: dst is the allocation just returned, with exactly bytes.len() writable bytes.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len()) };
        // SAFETY: the decoder is live and data is an initialized owned packet.
        let status = unsafe { dav1d_send_data(dec.0, Some(NonNull::from(&mut data.0))) }.0;
        if status != 0 {
            return Err(bad("bad AV1 packet"));
        }
        let mut frame = None;
        loop {
            let mut pic = Picture(Dav1dPicture::default());
            // SAFETY: the decoder is live and pic is writable and unreferenced.
            let status = unsafe { dav1d_get_picture(dec.0, Some(NonNull::from(&mut pic.0))) }.0;
            if again(status) {
                break;
            }
            if status != 0 {
                return Err(bad("bad AV1 picture"));
            }
            if frame.is_some() {
                return Err(bad("multiple AV1 pictures in packet"));
            }
            frame = Some(copy_picture(&pic.0, t)?);
        }
        emit(&frame.ok_or_else(|| bad("missing visible AV1 picture"))?)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn rejects_bad_av1_packet() {
        let bytes = [0xff, 0xff, 0xff, 0xff];
        let track = Track {
            width: 16,
            height: 16,
            packets: vec![Packet {
                offset: 0,
                size: bytes.len() as u32,
                pts_ns: 0,
            }],
            ..Track::default()
        };
        let mut emitted = 0;
        let result = decode(&mut Cursor::new(bytes), &track, |_| {
            emitted += 1;
            Ok(())
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(emitted, 0);
    }
}
