//! A PNG writer, RGBA8 only, so the app icon comes from the same code that
//! draws the tray mark rather than from a checked-in bitmap that can drift
//! away from it.
//!
//! Small on purpose: one `IHDR`, one `IDAT`, one `IEND`, filter type 0 on
//! every scanline, deflate through `flate2` (already in the tree for the
//! upload's gzip). No decoder, no colour types we do not emit. Everything
//! here is deterministic: the same pixels give the same bytes, which is
//! what lets the packaging step be re-run and compared.

use std::io::Write;

use flate2::Compression;
use flate2::write::ZlibEncoder;

const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

/// CRC-32 as PNG defines it (the same polynomial zlib uses), computed
/// directly rather than pulled in as a dependency for four chunks.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// `rgba` is `size * size * 4` bytes, row-major. Panics on any other
/// length: the callers are all in this repository and a wrong length is a
/// bug, not an input.
pub fn encode_rgba(rgba: &[u8], size: u32) -> Vec<u8> {
    assert_eq!(
        rgba.len(),
        (size as usize) * (size as usize) * 4,
        "rgba is not {size}x{size}"
    );
    let mut raw = Vec::with_capacity(rgba.len() + size as usize);
    for row in rgba.chunks_exact(size as usize * 4) {
        raw.push(0u8); // filter: none
        raw.extend_from_slice(row);
    }
    let mut z = ZlibEncoder::new(Vec::new(), Compression::best());
    z.write_all(&raw).expect("in-memory write");
    let compressed = z.finish().expect("in-memory finish");

    let mut out = Vec::with_capacity(compressed.len() + 64);
    out.extend_from_slice(&SIGNATURE);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&size.to_be_bytes());
    ihdr.extend_from_slice(&size.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit, RGBA, deflate, no filter, no interlace
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &compressed);
    chunk(&mut out, b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn chunks(png: &[u8]) -> Vec<(String, Vec<u8>)> {
        let mut out = Vec::new();
        let mut i = 8;
        while i + 12 <= png.len() {
            let len = u32::from_be_bytes(png[i..i + 4].try_into().unwrap()) as usize;
            let kind = String::from_utf8(png[i + 4..i + 8].to_vec()).unwrap();
            let body = png[i + 8..i + 8 + len].to_vec();
            let crc = u32::from_be_bytes(png[i + 8 + len..i + 12 + len].try_into().unwrap());
            assert_eq!(crc, crc32(&png[i + 4..i + 8 + len]), "{kind} CRC");
            out.push((kind, body));
            i += 12 + len;
        }
        assert_eq!(i, png.len(), "trailing bytes");
        out
    }

    #[test]
    fn the_file_is_a_png_a_decoder_would_accept() {
        let px = vec![7u8; 4 * 4 * 4];
        let png = encode_rgba(&px, 4);
        assert_eq!(&png[..8], &SIGNATURE);
        let cs = chunks(&png);
        let kinds: Vec<&str> = cs.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(kinds, ["IHDR", "IDAT", "IEND"]);
        assert_eq!(
            cs[0].1,
            vec![0, 0, 0, 4, 0, 0, 0, 4, 8, 6, 0, 0, 0],
            "4x4, 8-bit RGBA, no interlace"
        );
        assert!(cs[2].1.is_empty());
    }

    #[test]
    fn the_pixels_survive_the_round_trip() {
        // Inflate the IDAT and check every scanline: the filter byte and
        // then the row as it went in.
        let size = 3u32;
        let px: Vec<u8> = (0..(size * size * 4) as u8).collect();
        let png = encode_rgba(&px, size);
        let idat = chunks(&png)
            .into_iter()
            .find(|(k, _)| k == "IDAT")
            .unwrap()
            .1;
        let mut raw = Vec::new();
        flate2::read::ZlibDecoder::new(&idat[..])
            .read_to_end(&mut raw)
            .unwrap();
        assert_eq!(raw.len(), (size * (size * 4 + 1)) as usize);
        for (y, row) in raw.chunks_exact(size as usize * 4 + 1).enumerate() {
            assert_eq!(row[0], 0, "row {y} says filter none");
            assert_eq!(
                &row[1..],
                &px[y * size as usize * 4..(y + 1) * size as usize * 4]
            );
        }
    }

    #[test]
    fn the_same_pixels_give_the_same_bytes() {
        let px = vec![0x40u8; 8 * 8 * 4];
        assert_eq!(encode_rgba(&px, 8), encode_rgba(&px, 8));
    }

    #[test]
    fn the_crc_is_the_one_png_specifies() {
        // A known value: the CRC of the IEND chunk is fixed by the format.
        assert_eq!(crc32(b"IEND"), 0xae42_6082);
    }

    #[test]
    #[should_panic(expected = "rgba is not")]
    fn a_wrong_length_is_a_bug_and_says_so() {
        encode_rgba(&[0u8; 3], 4);
    }
}
