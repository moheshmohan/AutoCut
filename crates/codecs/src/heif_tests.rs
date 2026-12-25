use super::*;

fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    v.extend(kind);
    v.extend(body);
    v
}

fn full(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut b = ((u32::from(version) << 24) | flags).to_be_bytes().to_vec();
    b.extend(body);
    bx(kind, &b)
}

fn infe(id: u16, kind: &[u8; 4]) -> Vec<u8> {
    let mut b = id.to_be_bytes().to_vec();
    b.extend(0u16.to_be_bytes());
    b.extend(kind);
    b.push(0);
    full(b"infe", 2, 0, &b)
}

/// A HEIF file shaped like a phone's: a 2 × 2 grid (16 × 12 out of four 8 × 8 tiles, in `idat`)
/// turned a quarter anticlockwise, its tiles `hvc1` items in `mdat`, and an `Exif` item describing
/// it. The tiles' data is not HEVC (it cannot be decoded); everything around it is real.
fn phone_like(exif: &[u8]) -> Vec<u8> {
    let tile_data: Vec<Vec<u8>> = (0..4u8).map(|k| vec![k; 10]).collect();
    let mut exif_item = 0u32.to_be_bytes().to_vec();
    exif_item.extend(exif);
    let grid = [0u8, 0, 1, 1, 0, 16, 0, 12];
    let build = |mdat_at: u32| {
        let ftyp = bx(b"ftyp", &[b"heic".as_slice(), &0u32.to_be_bytes(), b"mif1", b"heic"].concat());
        let mut hdlr = vec![0u8; 4];
        hdlr.extend(b"pict");
        hdlr.extend([0u8; 13]);
        let mut iinf_body = 6u16.to_be_bytes().to_vec();
        for (id, k) in [(1u16, b"hvc1"), (2, b"hvc1"), (3, b"hvc1"), (4, b"hvc1"), (10, b"grid"), (20, b"Exif")] {
            iinf_body.extend(infe(id, k));
        }
        let mut dimg = 10u16.to_be_bytes().to_vec();
        dimg.extend(4u16.to_be_bytes());
        for t in 1..=4u16 {
            dimg.extend(t.to_be_bytes());
        }
        let mut cdsc = 20u16.to_be_bytes().to_vec();
        cdsc.extend(1u16.to_be_bytes());
        cdsc.extend(10u16.to_be_bytes());
        let iref = full(b"iref", 0, 0, &[bx(b"dimg", &dimg), bx(b"cdsc", &cdsc)].concat());
        let hvcc = bx(b"hvcC", &[1u8; 23]);
        let ispe_tile = full(b"ispe", 0, 0, &[8u32.to_be_bytes(), 8u32.to_be_bytes()].concat());
        let ispe_grid = full(b"ispe", 0, 0, &[16u32.to_be_bytes(), 12u32.to_be_bytes()].concat());
        let irot = bx(b"irot", &[1]);
        let mut colr = b"nclx".to_vec();
        colr.extend([0, 1, 0, 13, 0, 6, 0x80]);
        let ipco = bx(b"ipco", &[hvcc, ispe_tile, ispe_grid, irot, bx(b"colr", &colr)].concat());
        let mut ipma = 6u32.to_be_bytes().to_vec();
        for t in 1..=4u16 {
            ipma.extend(t.to_be_bytes());
            ipma.extend([2, 0x81, 0x82]);
        }
        ipma.extend(10u16.to_be_bytes());
        ipma.extend([3, 0x83, 0x84, 0x05]);
        ipma.extend(20u16.to_be_bytes());
        ipma.push(0);
        let iprp = bx(b"iprp", &[ipco, full(b"ipma", 0, 0, &ipma)].concat());
        // iloc v1: 4-byte offsets and lengths, no base, no index
        let mut iloc = vec![0x44, 0x00];
        iloc.extend(6u16.to_be_bytes());
        let mut at = mdat_at + 8;
        for (id, len) in (1..=4u16).map(|t| (t, 10u32)) {
            iloc.extend(id.to_be_bytes());
            iloc.extend(0u16.to_be_bytes());
            iloc.extend(0u16.to_be_bytes());
            iloc.extend(1u16.to_be_bytes());
            iloc.extend(at.to_be_bytes());
            iloc.extend(len.to_be_bytes());
            at += len;
        }
        iloc.extend(10u16.to_be_bytes());
        iloc.extend(1u16.to_be_bytes()); // construction method 1: idat
        iloc.extend(0u16.to_be_bytes());
        iloc.extend(1u16.to_be_bytes());
        iloc.extend(0u32.to_be_bytes());
        iloc.extend((grid.len() as u32).to_be_bytes());
        iloc.extend(20u16.to_be_bytes());
        iloc.extend(0u16.to_be_bytes());
        iloc.extend(0u16.to_be_bytes());
        iloc.extend(1u16.to_be_bytes());
        iloc.extend(at.to_be_bytes());
        iloc.extend((exif_item.len() as u32).to_be_bytes());
        let meta = full(
            b"meta",
            0,
            0,
            &[
                full(b"hdlr", 0, 0, &hdlr),
                full(b"pitm", 0, 0, &10u16.to_be_bytes()),
                full(b"iinf", 0, 0, &iinf_body),
                iref,
                iprp,
                bx(b"idat", &grid),
                full(b"iloc", 1, 0, &iloc),
            ]
            .concat(),
        );
        let mut file = ftyp;
        file.extend(meta);
        let mdat_body: Vec<u8> = tile_data.iter().flatten().copied().chain(exif_item.iter().copied()).collect();
        (file.len() as u32, [file, bx(b"mdat", &mdat_body)].concat())
    };
    let (mdat_at, _) = build(0);
    build(mdat_at).1
}

fn pic(w: u32, h: u32) -> Pic {
    // each pixel says where it is: (x, y, 0, 255)
    let rgba = (0..h).flat_map(|y| (0..w).flat_map(move |x| [x as u8, y as u8, 0, 255])).collect();
    Pic { w, h, rgba }
}

fn at(p: &Pic, x: u32, y: u32) -> (u8, u8) {
    let i = ((y * p.w + x) * 4) as usize;
    (p.rgba[i], p.rgba[i + 1])
}

#[test]
fn brands_tell_a_photo_from_a_movie() {
    let ftyp = |major: &[u8; 4], compat: &[&[u8; 4]]| {
        let mut b = major.to_vec();
        b.extend(0u32.to_be_bytes());
        for c in compat {
            b.extend(*c);
        }
        let mut v = bx(b"ftyp", &b);
        v.extend([0u8; 8]);
        v
    };
    assert!(sniff(&ftyp(b"heic", &[b"mif1", b"heic"])));
    assert!(sniff(&ftyp(b"mif1", &[b"heic"])));
    assert!(sniff(&ftyp(b"MiHE", &[b"mif1", b"MiHB"])), "an unknown major brand with a HEIF compatible one");
    assert!(!sniff(&ftyp(b"isom", &[b"mif1"])), "a movie stays the MP4 reader's");
    assert!(!sniff(&ftyp(b"msf1", &[b"heic"])), "an image sequence plays as a movie");
    assert!(!sniff(&ftyp(b"qt  ", &[])));
    assert!(!sniff(b"\x89PNG\r\n\x1a\n........"));
    assert!(!sniff(&[]));
}

#[test]
fn a_phone_like_file_is_read_whole() {
    let tiff = filmcraft_media::exif::build::block(Some(6), Some("2023:10:12 14:03:09"), Some("+04:00"), Some((25.1, 55.2)));
    let f = phone_like(&tiff);
    let h = Heif::parse("p.heic", &f).unwrap();
    assert_eq!(h.primary, 10);
    assert_eq!(h.kind_of(10), Some(*b"grid"));
    assert_eq!(h.inputs(10), vec![1, 2, 3, 4]);
    assert_eq!(h.data(10).unwrap(), vec![0, 0, 1, 1, 0, 16, 0, 12], "the grid's descriptor, from idat");
    assert_eq!(h.data(3).unwrap(), vec![2; 10], "a tile's data, from mdat");
    assert_eq!(h.size(10), Some((16, 12)));
    assert_eq!(h.props_of(10).filter(|p| matches!(p, Prop::Irot(1))).count(), 1);
    assert_eq!((h.nclx(10, None), h.nclx(1, None)), (Some((1, 13, 6, true)), None), "the grid's colour, not its tiles'");
    assert_eq!(h.nclx(1, h.nclx(10, None)), Some((1, 13, 6, true)), "…which they inherit");
    assert!(matches!(h.props_of(1).next(), Some(Prop::Hvcc(_))));
    // when and where, from the Exif item that describes the picture
    let e = exif(&f).unwrap();
    assert_eq!(e.taken_iso().as_deref(), Some("2023-10-12T14:03:09+04:00"));
    assert!(e.gps.is_some_and(|(la, lo)| (la - 25.1).abs() < 1e-4 && (lo - 55.2).abs() < 1e-4));
    // the tiles are not HEVC: an error saying so, not a panic
    let e = decode("p.heic", &f).unwrap_err().to_string();
    assert!(e.contains("p.heic") && e.contains("HEVC"), "{e}");
}

#[test]
fn transformations_turn_mirror_and_crop() {
    // a quarter turn anticlockwise: the top-right corner comes to the top left
    let r = rotate(pic(4, 2), 1);
    assert_eq!((r.w, r.h), (2, 4));
    assert_eq!(at(&r, 0, 0), (3, 0));
    assert_eq!(at(&r, 1, 3), (0, 1));
    let r = rotate(pic(4, 2), 2);
    assert_eq!(at(&r, 0, 0), (3, 1));
    let r = rotate(pic(4, 2), 3);
    assert_eq!((r.w, r.h, at(&r, 0, 0)), (2, 4, (0, 1)));
    assert_eq!(rotate(pic(4, 2), 0).rgba, pic(4, 2).rgba);
    // mirrors: about a vertical axis (left and right swap), about a horizontal one
    assert_eq!(at(&mirror(pic(4, 2), 0), 0, 0), (3, 0));
    assert_eq!(at(&mirror(pic(4, 2), 1), 0, 0), (0, 1));
    // the clean aperture: a 4 × 2 window centred in an 8 × 6 picture
    let c = clap(pic(8, 6), [4.0, 2.0, 0.0, 0.0]);
    assert_eq!((c.w, c.h, at(&c, 0, 0)), (4, 2, (2, 2)));
    // …moved right by 2: still inside
    let c = clap(pic(8, 6), [4.0, 2.0, 2.0, 0.0]);
    assert_eq!(at(&c, 0, 0), (4, 2));
    // hostile apertures leave the picture be, or crop within it
    for bad in [[f64::NAN, 2.0, 0.0, 0.0], [0.0, 0.0, 0.0, 0.0], [1e9, 1e9, -1e9, 1e9], [3.0, 3.0, 1e9, -1e9]] {
        let c = clap(pic(8, 6), bad);
        assert!(c.w >= 1 && c.h >= 1 && c.rgba.len() == (c.w * c.h * 4) as usize, "{bad:?}");
    }
    let empty = clap(Pic { w: 0, h: 0, rgba: Vec::new() }, [1.0, 1.0, 0.0, 0.0]);
    assert_eq!((empty.w, empty.h), (0, 0));
}

#[test]
fn damaged_files_are_errors_not_crashes() {
    let good = phone_like(&filmcraft_media::exif::build::block(None, Some("2023:10:12 14:03:09"), None, None));
    for n in 0..good.len() {
        let r = std::panic::catch_unwind(|| decode("cut.heic", &good[..n]).map(|p| p.0));
        assert!(r.expect("no panic on truncation").is_err());
        let _ = std::panic::catch_unwind(|| exif(&good[..n])).expect("no panic reading EXIF");
    }
    for i in 0..good.len() {
        for bit in [0x01u8, 0x08, 0x80] {
            let mut b = good.clone();
            b[i] ^= bit;
            let _ = std::panic::catch_unwind(|| decode("flip.heic", &b).map(|p| p.0)).expect("no panic on a bit flip");
            let _ = std::panic::catch_unwind(|| exif(&b)).expect("no panic reading EXIF");
        }
    }
    // a grid that claims to be enormous is refused before anything is decoded
    let mut huge = good.clone();
    let at = huge.windows(8).position(|w| w == [0, 0, 1, 1, 0, 16, 0, 12]).unwrap();
    huge[at + 4..at + 8].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
    let e = decode("huge.heic", &huge).unwrap_err().to_string();
    assert!(e.contains("megapixels"), "{e}");
    // …and so is a tile far larger than its share of the grid (8192 × 8 in a 16 × 12 grid of 2 × 2)
    let mut wide = good.clone();
    let at = wide.windows(12).position(|w| w == [b'i', b's', b'p', b'e', 0, 0, 0, 0, 0, 0, 0, 8]).unwrap();
    wide[at + 8..at + 12].copy_from_slice(&8192u32.to_be_bytes());
    let e = decode("wide-tile.heic", &wide).unwrap_err().to_string();
    assert!(e.contains("8192 × 8 tile"), "{e}");
}

/// A tile that several cells of a grid show is decoded once and laid in each of them; tiles that
/// name the same bytes over and over are refused before any is decoded.
#[test]
fn a_grid_reads_a_repeated_tile_once() {
    assert_eq!(tile_cells(&[1, 2, 3, 4]), [(1, vec![0]), (2, vec![1]), (3, vec![2]), (4, vec![3])]);
    assert_eq!(tile_cells(&[7, 9, 7, 7]), [(7, vec![0, 2, 3]), (9, vec![1])]);
    assert_eq!(tile_cells(&[5; MAX_TILES]), [(5, (0..MAX_TILES).collect::<Vec<_>>())]);

    // the four tiles of a phone's photo, each made to name the whole file
    let mut f = phone_like(&filmcraft_media::exif::build::block(None, None, None, None));
    let whole = (f.len() as u32).to_be_bytes();
    let iloc = f.windows(4).position(|w| w == b"iloc").unwrap();
    // after the type: version and flags, the field sizes, the item count
    let first = iloc + 4 + 4 + 2 + 2;
    for k in 0..4 {
        // an item: its id, construction method, data reference and extent count, then the extent
        let extent = first + k * 16 + 8;
        f[extent..extent + 4].copy_from_slice(&[0; 4]);
        f[extent + 4..extent + 8].copy_from_slice(&whole);
    }
    assert_eq!(Heif::parse("p.heic", &f).unwrap().data(2).unwrap().len(), f.len(), "the test's own patch");
    let e = decode("p.heic", &f).unwrap_err().to_string();
    assert!(e.contains("more data than the file"), "{e}");
}

/// A real HEIC made by macOS's `sips` (an external fixture generator, like ffmpeg elsewhere; the
/// test is skipped where it is not installed) decodes to the picture it was made from.
#[test]
fn a_heic_from_sips_decodes_to_its_picture() {
    let Ok(sips) = std::process::Command::new("sips").arg("--help").output() else {
        eprintln!("sips not installed: skipped");
        return;
    };
    if !sips.status.success() && sips.stdout.is_empty() {
        eprintln!("sips not usable: skipped");
        return;
    }
    let dir = std::env::temp_dir().join(format!("filmcraft-heif-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // 1300 × 700: three tiles across and two down, cut at the edges
    let (w, h) = (1300u32, 700u32);
    let src =
        image::RgbImage::from_fn(w, h, |x, y| image::Rgb([(x * 255 / w) as u8, (y * 255 / h) as u8, if (x / 100 + y / 100) % 2 == 0 { 40 } else { 200 }]));
    let jpg = dir.join("src.jpg");
    image::DynamicImage::ImageRgb8(src.clone()).save_with_format(&jpg, image::ImageFormat::Jpeg).unwrap();
    let heic = dir.join("src.heic");
    let made = std::process::Command::new("sips").args(["-s", "format", "heic"]).arg(&jpg).arg("--out").arg(&heic).output().unwrap();
    if !made.status.success() || !heic.exists() {
        eprintln!("sips made no HEIC: skipped ({})", String::from_utf8_lossy(&made.stderr));
        return;
    }
    let bytes = std::fs::read(&heic).unwrap();
    assert!(sniff(&bytes));
    let (dw, dh, rgba) = decode("src.heic", &bytes).unwrap();
    assert_eq!((dw, dh), (w, h));
    let mut diff = 0u64;
    for (k, p) in src.pixels().enumerate() {
        for c in 0..3 {
            diff += u64::from(p.0[c].abs_diff(rgba[k * 4 + c]));
        }
    }
    let mean = diff as f64 / (f64::from(w * h) * 3.0);
    assert!(mean < 8.0, "mean difference {mean:.2} levels");
    // and as a media source, through the opener the engine registers
    let s = crate::open_bytes("src.heic", bytes.into()).unwrap();
    assert_eq!(s.info().kind, filmcraft_media::MediaKind::Still);
    assert_eq!(s.info().video.as_ref().map(|v| (v.width, v.height)), Some((w, h)));
    std::fs::remove_dir_all(&dir).ok();
}

/// One item of a test AVIF: its id, its AV1 data, its `ispe` size, and whether it is the alpha
/// image of item 1 (`auxC` alpha, `auxl`).
struct AvifItem<'a> {
    id: u16,
    data: &'a [u8],
    size: (u32, u32),
    alpha: bool,
}

/// An AVIF file of `items` (item 1 primary), every item turned by `irot` when `turned` (the alpha
/// too when `alpha_turned`), and a `prem` reference from item 1 to the alpha when `prem`.
fn avif(items: &[AvifItem], turned: bool, alpha_turned: bool, prem: bool) -> Vec<u8> {
    let build = |mdat_at: u32| {
        let ftyp = bx(b"ftyp", &[b"avif".as_slice(), &0u32.to_be_bytes(), b"avif", b"mif1", b"miaf"].concat());
        let mut hdlr = vec![0u8; 4];
        hdlr.extend(b"pict");
        hdlr.extend([0u8; 13]);
        let mut iinf_body = (items.len() as u16).to_be_bytes().to_vec();
        for it in items {
            iinf_body.extend(infe(it.id, b"av01"));
        }
        let mut refs = Vec::new();
        for it in items.iter().filter(|it| it.alpha) {
            let mut auxl = it.id.to_be_bytes().to_vec();
            auxl.extend(1u16.to_be_bytes());
            auxl.extend(1u16.to_be_bytes());
            refs.push(bx(b"auxl", &auxl));
            if prem {
                let mut p = 1u16.to_be_bytes().to_vec();
                p.extend(1u16.to_be_bytes());
                p.extend(it.id.to_be_bytes());
                refs.push(bx(b"prem", &p));
            }
        }
        // properties: 1 av1C, 2 irot, 3 auxC, then one ispe an item
        let mut props = vec![bx(b"av1C", &[0x81, 0x00, 0x0C, 0x00]), bx(b"irot", &[1])];
        let mut urn = vec![0u8; 4];
        urn.extend(b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha\0");
        props.push(bx(b"auxC", &urn));
        for it in items {
            props.push(full(b"ispe", 0, 0, &[it.size.0.to_be_bytes(), it.size.1.to_be_bytes()].concat()));
        }
        let mut ipma = (items.len() as u32).to_be_bytes().to_vec();
        for (k, it) in items.iter().enumerate() {
            let mut list = vec![0x81, 4 + k as u8];
            if (turned && !it.alpha) || (alpha_turned && it.alpha) {
                list.push(0x82);
            }
            if it.alpha {
                list.push(0x03);
            }
            ipma.extend(it.id.to_be_bytes());
            ipma.push(list.len() as u8);
            ipma.extend(list);
        }
        let iprp = bx(b"iprp", &[bx(b"ipco", &props.concat()), full(b"ipma", 0, 0, &ipma)].concat());
        let mut iloc = vec![0x44, 0x00];
        iloc.extend((items.len() as u16).to_be_bytes());
        let mut at = mdat_at + 8;
        for it in items {
            iloc.extend(it.id.to_be_bytes());
            iloc.extend(0u16.to_be_bytes());
            iloc.extend(1u16.to_be_bytes());
            iloc.extend(at.to_be_bytes());
            iloc.extend((it.data.len() as u32).to_be_bytes());
            at += it.data.len() as u32;
        }
        let mut meta_body = vec![full(b"hdlr", 0, 0, &hdlr), full(b"pitm", 0, 0, &1u16.to_be_bytes()), full(b"iinf", 0, 0, &iinf_body)];
        if !refs.is_empty() {
            meta_body.push(full(b"iref", 0, 0, &refs.concat()));
        }
        meta_body.extend([iprp, full(b"iloc", 0, 0, &iloc)]);
        let mut file = ftyp;
        file.extend(full(b"meta", 0, 0, &meta_body.concat()));
        let mdat_body: Vec<u8> = items.iter().flat_map(|it| it.data.iter().copied()).collect();
        (file.len() as u32, [file, bx(b"mdat", &mdat_body)].concat())
    };
    let (mdat_at, _) = build(0);
    build(mdat_at).1
}

/// An AVIF that ffmpeg (libsvtav1, an external fixture generator) wrote, and the AV1 temporal
/// unit of its primary item. `None` (the tests skip) without ffmpeg or its AV1 encoder.
fn ffmpeg_avif(name: &str, pix_fmt: &str) -> Option<(Vec<u8>, Vec<u8>)> {
    let ff = filmcraft_testkit::oracle::ffmpeg_or_skip("AVIF stills")?;
    let path = filmcraft_testkit::fixtures::fixtures_dir("codecs/avif").join(name);
    let made = filmcraft_testkit::fixtures::generate(&path, |tmp| {
        std::process::Command::new(&ff)
            .args(["-y", "-v", "error", "-f", "lavfi", "-i", "testsrc2=size=96x64", "-frames:v", "1", "-c:v", "libsvtav1", "-pix_fmt", pix_fmt, "-f", "avif"])
            .arg(tmp)
            .status()
            .is_ok_and(|s| s.success())
    });
    let Some(path) = made else {
        eprintln!("SKIPPED: ffmpeg cannot write an AVIF with libsvtav1");
        return None;
    };
    let bytes = std::fs::read(path).ok()?;
    let h = Heif::parse(name, &bytes).ok()?;
    let data = h.data(h.primary).ok()?;
    Some((bytes, data))
}

/// AVIF stills were refused ("AVIF (AV1) images"). ffmpeg's files decode: the AV1 planes exactly
/// as libdav1d gives them, the picture within a few levels of ffmpeg's RGB, also as a media
/// source.
#[test]
fn avif_from_ffmpeg_decodes_like_dav1d() {
    for (name, pix_fmt, plane_fmt) in [("t420.avif", "yuv420p", "yuv420p"), ("t420p10.avif", "yuv420p10le", "yuv420p10le")] {
        let Some((bytes, data)) = ffmpeg_avif(name, pix_fmt) else { return };
        assert!(sniff(&bytes), "{name}");
        let path = filmcraft_testkit::fixtures::fixtures_dir("codecs/avif").join(name);
        let ff = filmcraft_testkit::oracle::ffmpeg_or_skip("AVIF stills").unwrap();
        let run =
            |fmt: &str| std::process::Command::new(&ff).args(["-v", "error", "-i"]).arg(&path).args(["-f", "rawvideo", "-pix_fmt", fmt, "-"]).output().unwrap();
        // the planes: our AV1 decoder on the item's data against libdav1d
        let mut dec = filmcraft_av1::Decoder::with_threads(1);
        let mut pics = dec.decode(&data).unwrap();
        pics.extend(dec.flush());
        let p = pics.into_iter().next().unwrap();
        let ours: Vec<u8> = if p.bit_depth == 8 {
            p.planes.iter().flat_map(|pl| pl.iter().map(|&v| v as u8)).collect()
        } else {
            p.planes.iter().flat_map(|pl| pl.iter().flat_map(|v| v.to_le_bytes())).collect()
        };
        let theirs = run(plane_fmt);
        if !theirs.status.success() {
            eprintln!("SKIPPED: ffmpeg cannot decode {name}");
            return;
        }
        assert!(ours == theirs.stdout, "{name}: AV1 planes differ from libdav1d's");
        // the picture
        let (w, h, rgba, alpha) = decode_with_alpha(name, &bytes).unwrap();
        assert_eq!((w, h, alpha), (96, 64, false), "{name}");
        let rgb = run("rgb24").stdout;
        assert_eq!(rgb.len(), 96 * 64 * 3);
        let diff: u64 =
            rgba.as_chunks::<4>().0.iter().zip(rgb.as_chunks::<3>().0).map(|(a, b)| (0..3).map(|c| u64::from(a[c].abs_diff(b[c]))).sum::<u64>()).sum();
        let mean = diff as f64 / (96.0 * 64.0 * 3.0);
        assert!(mean < 4.0, "{name}: mean difference {mean:.2} levels");
        let s = crate::open_bytes(name, bytes.clone().into()).unwrap();
        assert_eq!(s.info().kind, filmcraft_media::MediaKind::Still);
        assert_eq!(s.info().video.as_ref().map(|v| (v.width, v.height, v.has_alpha)), Some((96, 64, false)));
    }
}

/// An alpha auxiliary image (`auxC` alpha, `auxl`) gives the alpha, its luma the value; with
/// `prem` the colour is divided by it; an alpha image turned unlike its colour image is left out.
/// The alpha item here carries the colour item's own AV1 data, so its luma is known.
#[test]
fn avif_alpha_images_give_the_alpha() {
    let Some((_, data)) = ffmpeg_avif("t420.avif", "yuv420p") else { return };
    let colour = AvifItem { id: 1, data: &data, size: (96, 64), alpha: false };
    let opaque = decode_with_alpha("o.avif", &avif(&[AvifItem { id: 1, data: &data, size: (96, 64), alpha: false }], false, false, false)).unwrap();
    assert!(!opaque.3);
    // the alpha item decodes to the same picture, so its "luma" through RGB is the red channel
    let (w, h, rgba, alpha) =
        decode_with_alpha("a.avif", &avif(&[AvifItem { id: 1, ..colour }, AvifItem { id: 2, data: &data, size: (96, 64), alpha: true }], false, false, false))
            .unwrap();
    assert!(alpha);
    assert_eq!((w, h), (96, 64));
    for (k, (p, o)) in rgba.as_chunks::<4>().0.iter().zip(opaque.2.as_chunks::<4>().0).enumerate() {
        assert_eq!((p[0], p[1], p[2], p[3]), (o[0], o[1], o[2], o[0]), "pixel {k}");
    }
    // premultiplied: the colour divided by the alpha
    let (_, _, prem, _) =
        decode_with_alpha("p.avif", &avif(&[AvifItem { id: 1, ..colour }, AvifItem { id: 2, data: &data, size: (96, 64), alpha: true }], false, false, true))
            .unwrap();
    for (p, o) in prem.as_chunks::<4>().0.iter().zip(opaque.2.as_chunks::<4>().0) {
        let a = o[0];
        let un = |c: u8| if a == 0 { 0 } else { (u16::from(c) * 255 / u16::from(a)).min(255) as u8 };
        assert_eq!(p, &[un(o[0]), un(o[1]), un(o[2]), a]);
    }
    // both turned: the alpha turns with the colour; only the colour turned: an alpha without its
    // own turn takes the colour's; the alpha turned alone: left out
    let both =
        decode_with_alpha("b.avif", &avif(&[AvifItem { id: 1, ..colour }, AvifItem { id: 2, data: &data, size: (96, 64), alpha: true }], true, true, false))
            .unwrap();
    let colour_only =
        decode_with_alpha("c.avif", &avif(&[AvifItem { id: 1, ..colour }, AvifItem { id: 2, data: &data, size: (96, 64), alpha: true }], true, false, false))
            .unwrap();
    assert_eq!((both.0, both.1), (64, 96));
    assert_eq!(both.2, colour_only.2);
    assert!(both.2.as_chunks::<4>().0.iter().all(|p| p[3] == p[0]));
    let alpha_only =
        decode_with_alpha("x.avif", &avif(&[AvifItem { id: 1, ..colour }, AvifItem { id: 2, data: &data, size: (96, 64), alpha: true }], false, true, false))
            .unwrap();
    assert!(!alpha_only.3, "an alpha turned unlike its colour is left out");
}

/// The decoder may show only the picture the item declares: data of a 96 × 64 picture in an item
/// whose `ispe` says 8 × 8 is refused before the picture is built.
#[test]
fn avif_pictures_larger_than_declared_are_refused() {
    let Some((_, data)) = ffmpeg_avif("t420.avif", "yuv420p") else { return };
    let e = decode("small.avif", &avif(&[AvifItem { id: 1, data: &data, size: (8, 8), alpha: false }], false, false, false)).unwrap_err().to_string();
    assert!(e.contains("too large"), "{e}");
    assert!(decode("ok.avif", &avif(&[AvifItem { id: 1, data: &data, size: (96, 64), alpha: false }], false, false, false)).is_ok());
}

#[test]
fn damaged_avif_files_are_errors() {
    // junk AV1 data, and no av1C
    let junk = vec![0x12u8, 0x00, 0x0A, 0x0B, 0, 0, 0, 0x2A, 0xFF, 0x13];
    let f = avif(&[AvifItem { id: 1, data: &junk, size: (16, 16), alpha: false }], false, false, false);
    assert!(sniff(&f));
    assert!(decode("junk.avif", &f).is_err());
    let at = f.windows(4).position(|w| w == b"av1C").unwrap();
    let mut no_config = f.clone();
    no_config[at..at + 4].copy_from_slice(b"xxxx");
    assert!(decode("noconf.avif", &no_config).unwrap_err().to_string().contains("av1C"));
    // truncations and bit flips of a real file never panic
    let Some((bytes, _)) = ffmpeg_avif("t420.avif", "yuv420p") else { return };
    for n in (0..bytes.len()).step_by(3) {
        let r = std::panic::catch_unwind(|| decode("cut.avif", &bytes[..n]).map(|p| p.0));
        assert!(r.is_ok(), "panic at {n} bytes");
    }
    for i in 0..bytes.len() {
        for bit in [0x01u8, 0x10, 0x80] {
            let mut b = bytes.clone();
            b[i] ^= bit;
            assert!(std::panic::catch_unwind(|| decode("flip.avif", &b).map(|p| p.0)).is_ok(), "panic flipping byte {i}");
        }
    }
}
