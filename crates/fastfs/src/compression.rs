use std::io::{self, Read};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Compression {
    Zstd,
    Gzip,
    Xz,
    Bzip2,
    Lz4,
    Lzma,
    Brotli,
}

pub(crate) fn by_extension(path: &std::path::Path) -> Option<Compression> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "lzma" => Some(Compression::Lzma),
        "br" => Some(Compression::Brotli),
        _ => None,
    }
}

pub(crate) fn detect(bytes: &[u8]) -> Option<Compression> {
    if bytes.starts_with(b"\x1f\x8b") {
        return Some(Compression::Gzip);
    }
    if bytes.starts_with(b"\xfd7zXZ\0") {
        return Some(Compression::Xz);
    }
    if bytes.starts_with(b"BZh") {
        return Some(Compression::Bzip2);
    }
    if bytes.starts_with(b"\x04\x22\x4d\x18") {
        return Some(Compression::Lz4);
    }
    let prefix: [u8; 4] = bytes.get(..4)?.try_into().ok()?;
    let magic = u32::from_le_bytes(prefix);
    if magic == 0xFD2F_B528 || magic & 0xFFFF_FFF0 == 0x184D_2A50 {
        Some(Compression::Zstd)
    } else {
        None
    }
}

pub(crate) fn decoder<'a, R: Read + 'a>(
    kind: Compression,
    reader: R,
) -> io::Result<Box<dyn Read + 'a>> {
    Ok(match kind {
        Compression::Zstd => Box::new(crate::native_scanner::ZstdReader::new(reader)?),
        Compression::Gzip => Box::new(flate2::read::MultiGzDecoder::new(reader)),
        Compression::Xz => Box::new(xz2::read::XzDecoder::new_multi_decoder(reader)),
        Compression::Bzip2 => Box::new(bzip2::read::MultiBzDecoder::new(reader)),
        Compression::Lz4 => Box::new(lz4_flex::frame::FrameDecoder::new(reader)),
        Compression::Lzma => Box::new(xz2::read::XzDecoder::new_stream(
            reader,
            xz2::stream::Stream::new_auto_decoder(512 * 1024 * 1024, 0)?,
        )),
        Compression::Brotli => Box::new(brotli::Decompressor::new(reader, 64 * 1024)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};

    #[test]
    fn all_codecs_round_trip_and_write_integration_fixtures() {
        let input = b"before\nfoo 12 foo\nbetween\nbar 34\nafter\n";
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gzip.write_all(input).unwrap();
        let mut xz = xz2::write::XzEncoder::new(Vec::new(), 1);
        xz.write_all(input).unwrap();
        let mut bz = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
        bz.write_all(input).unwrap();
        let mut lz4 = lz4_flex::frame::FrameEncoder::new(Vec::new());
        lz4.write_all(input).unwrap();
        let stream = xz2::stream::Stream::new_lzma_encoder(
            &xz2::stream::LzmaOptions::new_preset(1).unwrap(),
        )
        .unwrap();
        let mut lzma = xz2::write::XzEncoder::new_stream(Vec::new(), stream);
        lzma.write_all(input).unwrap();
        let mut brotli = Vec::new();
        brotli::CompressorReader::new(Cursor::new(input), 4096, 1, 22)
            .read_to_end(&mut brotli)
            .unwrap();
        let fixtures = [
            ("gz", Compression::Gzip, gzip.finish().unwrap()),
            ("xz", Compression::Xz, xz.finish().unwrap()),
            ("bz2", Compression::Bzip2, bz.finish().unwrap()),
            ("lz4", Compression::Lz4, lz4.finish().unwrap()),
            ("lzma", Compression::Lzma, lzma.finish().unwrap()),
            ("br", Compression::Brotli, brotli),
            (
                "zst",
                Compression::Zstd,
                zstd::stream::encode_all(Cursor::new(input), 1).unwrap(),
            ),
        ];
        let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/compression-fixtures");
        std::fs::create_dir_all(&directory).unwrap();
        for (ext, kind, bytes) in fixtures {
            let mut actual = Vec::new();
            decoder(kind, Cursor::new(&bytes))
                .unwrap()
                .read_to_end(&mut actual)
                .unwrap();
            assert_eq!(actual, input, "{ext}");
            if !matches!(kind, Compression::Brotli | Compression::Lzma) {
                assert_eq!(detect(&bytes), Some(kind));
            }
            std::fs::write(directory.join(format!("sample.{ext}")), bytes).unwrap();
        }
    }

    #[test]
    fn gzip_and_xz_concatenated_members_and_damage() {
        for kind in [Compression::Gzip, Compression::Xz] {
            let encode = |data: &[u8]| -> Vec<u8> {
                match kind {
                    Compression::Gzip => {
                        let mut writer =
                            flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
                        writer.write_all(data).unwrap();
                        writer.finish().unwrap()
                    }
                    _ => {
                        let mut writer = xz2::write::XzEncoder::new(Vec::new(), 1);
                        writer.write_all(data).unwrap();
                        writer.finish().unwrap()
                    }
                }
            };
            let mut bytes = encode(b"first\n");
            bytes.extend(encode(b"second\n"));
            let mut actual = Vec::new();
            decoder(kind, Cursor::new(&bytes))
                .unwrap()
                .read_to_end(&mut actual)
                .unwrap();
            assert_eq!(actual, b"first\nsecond\n");
            bytes.truncate(bytes.len() - 3);
            assert!(
                decoder(kind, Cursor::new(bytes))
                    .unwrap()
                    .read_to_end(&mut Vec::new())
                    .is_err()
            );
        }
    }
}
