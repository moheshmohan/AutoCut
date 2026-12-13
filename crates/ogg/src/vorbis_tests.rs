//! Vorbis modes on synthetic headers.

use super::vorbis::*;
use super::*;

/// Bits written least significant first, as Vorbis reads them.
#[derive(Default)]
struct BitWriter {
    bytes: Vec<u8>,
    bits: u64,
}

impl BitWriter {
    fn put(&mut self, value: u32, n: u32) -> &mut Self {
        for k in 0..n {
            if self.bits.is_multiple_of(8) {
                self.bytes.push(0);
            }
            let bit = ((value >> k) & 1) as u8;
            let last = self.bytes.len() - 1;
            self.bytes[last] |= bit << (self.bits % 8);
            self.bits += 1;
        }
        self
    }
}

/// An identification header: one channel at 44.1 kHz, blocks of 256 and 2048 samples.
fn identification() -> Vec<u8> {
    let mut h = b"\x01vorbis".to_vec();
    h.extend_from_slice(&0u32.to_le_bytes());
    h.push(1);
    h.extend_from_slice(&44_100u32.to_le_bytes());
    h.extend_from_slice(&[0; 12]);
    h.push(0xB8);
    h.push(1);
    h
}

/// The smallest setup header: one codebook, floor 1, residue 0 and mapping, then `modes` with the
/// given block flags.
fn setup(modes: &[bool]) -> Vec<u8> {
    setup_with(modes, Codebook { dims: 1, lookup: 0 }, 0, 0)
}

/// The codebook of [`setup_with`]: 2 entries of length 1 with `dims` dimensions and lookup type
/// `lookup` (0, or 1 with 1-bit values).
#[derive(Clone, Copy)]
struct Codebook {
    dims: u32,
    lookup: u32,
}

/// [`setup`] with the given codebook and the floor and residue its one mapping's submap names.
fn setup_with(modes: &[bool], book: Codebook, floor: u32, residue: u32) -> Vec<u8> {
    let plain_floor = |w: &mut BitWriter| {
        // one floor 1 with no partitions: multiplier and range bits
        w.put(0, 6).put(1, 16).put(0, 5).put(0, 2).put(0, 4);
    };
    let plain_residue = |w: &mut BitWriter| {
        // one residue 0 with one classification, classbook 0 and no books
        w.put(0, 6).put(0, 16).put(0, 24).put(0, 24).put(0, 24).put(0, 6).put(0, 8).put(0, 3).put(0, 1);
    };
    setup_parts(modes, book, floor, residue, &plain_floor, &plain_residue)
}

/// [`setup_with`] with the floor and residue configurations written by the given closures, each
/// starting with its count of 0 (one entry).
fn setup_parts(
    modes: &[bool],
    book: Codebook,
    floor: u32,
    residue: u32,
    write_floor: &dyn Fn(&mut BitWriter),
    write_residue: &dyn Fn(&mut BitWriter),
) -> Vec<u8> {
    let mut w = BitWriter::default();
    // one codebook: 2 entries of length 1
    w.put(0, 8).put(0x56_4342, 24).put(book.dims, 16).put(2, 24).put(0, 1).put(0, 1).put(0, 5).put(0, 5).put(book.lookup, 4);
    if book.lookup == 1 {
        // minimum value, delta, 1-bit values, no sequence flag, then the values themselves
        w.put(0, 32).put(0, 32).put(0, 4).put(0, 1);
        let values = if book.dims == 0 { 0 } else { lookup1_values(2, book.dims) };
        for _ in 0..values {
            w.put(0, 1);
        }
    }
    // one time-domain transform
    w.put(0, 6).put(0, 16);
    write_floor(&mut w);
    write_residue(&mut w);
    // one mapping: one submap, no coupling, reserved bits, the submap's time, floor and residue
    w.put(0, 6).put(0, 16).put(0, 1).put(0, 1).put(0, 2).put(0, 8).put(floor, 8).put(residue, 8);
    w.put(modes.len() as u32 - 1, 6);
    for &long in modes {
        w.put(u32::from(long), 1).put(0, 16).put(0, 16).put(0, 8);
    }
    w.put(1, 1);
    let mut h = b"\x05vorbis".to_vec();
    h.extend_from_slice(&w.bytes);
    h
}

#[test]
fn the_identification_header_gives_both_block_sizes() {
    let info = VorbisInfo::parse(&identification()).unwrap();
    assert_eq!((info.blocksize_0, info.blocksize_1), (256, 2048));
    assert_eq!((info.channels, info.sample_rate), (1, 44_100));
}

#[test]
fn modes_come_from_the_end_of_the_setup_header() {
    let modes = VorbisModes::parse(&identification(), &setup(&[false, true, true])).unwrap();
    assert_eq!(modes.blocksizes, [256, 2048]);
    assert_eq!(modes.long, [false, true, true]);
    // two bits of mode number after the packet-type bit
    assert_eq!(modes.blocksize(0b000), Some(256));
    assert_eq!(modes.blocksize(0b100), Some(2048));
    assert_eq!(modes.blocksize(0b110), None, "a mode the header does not have");
    assert_eq!(modes.blocksize(0b001), None, "not an audio packet");
}

#[test]
fn a_packet_too_short_for_its_window_flags_has_no_block_size() {
    // 64 modes: six bits of mode number, so a long block's two window flags reach the second byte
    let mut flags = vec![false; 64];
    flags[1] = true;
    let modes = VorbisModes::parse(&identification(), &setup(&flags)).unwrap();
    assert_eq!(modes.packet_blocksize([0b10, 0], 1), None, "the long packet ends inside its header");
    assert_eq!(modes.packet_blocksize([0b10, 0], 2), Some(2048));
    assert_eq!(modes.packet_blocksize([0b00, 0], 1), Some(256));
    assert_eq!(modes.packet_blocksize([0b00, 0], 0), None, "an empty packet");
}

#[test]
fn damaged_headers_give_no_modes() {
    let id = identification();
    let full = setup(&[false, true]);
    for cut in 0..full.len() {
        assert_eq!(VorbisModes::parse(&id, &full[..cut]), None, "setup cut to {cut} bytes");
    }
    for cut in 0..id.len() {
        assert_eq!(VorbisModes::parse(&id[..cut], &full), None, "identification cut to {cut} bytes");
    }
    let mut no_framing = full.clone();
    *no_framing.last_mut().unwrap() = 0;
    assert_eq!(VorbisModes::parse(&id, &no_framing), None);
    let mut long_first = id.clone();
    long_first[28] = 0x8B;
    assert_eq!(VorbisModes::parse(&long_first, &full), None, "short block larger than the long one");
    let mut huge = id.clone();
    huge[28] = 0xFF;
    assert_eq!(VorbisModes::parse(&huge, &full), None, "blocks of 32768");
    let mut version_1 = id.clone();
    version_1[7] = 1;
    assert_eq!(VorbisModes::parse(&version_1, &full), None, "not Vorbis I");
    let mut no_channels = id.clone();
    no_channels[11] = 0;
    assert_eq!(VorbisModes::parse(&no_channels, &full), None, "no channels");
    // every bit of the setup header flipped: no panic, and a header that still reads has modes
    for bit in 0..full.len() * 8 {
        let mut s = full.clone();
        s[bit / 8] ^= 1 << (bit % 8);
        if let Some(m) = VorbisModes::parse(&id, &s) {
            assert!(!m.long.is_empty() && m.long.len() <= 64, "bit {bit}");
        }
    }
}

#[test]
fn a_zero_sample_rate_gives_no_modes() {
    let full = setup(&[false, true]);
    assert!(VorbisModes::parse(&identification(), &full).is_some());
    let mut no_rate = identification();
    no_rate[12..16].copy_from_slice(&0u32.to_le_bytes());
    assert_eq!(VorbisModes::parse(&no_rate, &full), None);
}

#[test]
fn a_mapping_names_only_configured_floors_and_residues() {
    let id = identification();
    let plain = Codebook { dims: 1, lookup: 0 };
    assert!(VorbisModes::parse(&id, &setup_with(&[false, true], plain, 0, 0)).is_some());
    assert_eq!(VorbisModes::parse(&id, &setup_with(&[false, true], plain, 1, 0)), None, "floor 1 of one floor");
    assert_eq!(VorbisModes::parse(&id, &setup_with(&[false, true], plain, 0, 1)), None, "residue 1 of one residue");
}

/// The setup of [`setup_with`] with one floor 1 (partition list, then classes) and one residue.
fn books_setup(floor: &dyn Fn(&mut BitWriter), residue: &dyn Fn(&mut BitWriter)) -> Option<VorbisModes> {
    let plain = Codebook { dims: 1, lookup: 0 };
    VorbisModes::parse(&identification(), &setup_parts(&[false, true], plain, 0, 0, floor, residue))
}

#[test]
fn residue_books_name_configured_codebooks() {
    let residue = |classbook: u32, book: u32| {
        move |w: &mut BitWriter| {
            // one classification with the first cascade bit set, which names one book
            w.put(0, 6).put(0, 16).put(0, 24).put(0, 24).put(0, 24).put(0, 6).put(classbook, 8).put(1, 3).put(0, 1);
            w.put(book, 8);
        }
    };
    let floor = |w: &mut BitWriter| {
        w.put(0, 6).put(1, 16).put(0, 5).put(0, 2).put(0, 4);
    };
    assert!(books_setup(&floor, &residue(0, 0)).is_some());
    assert_eq!(books_setup(&floor, &residue(1, 0)), None, "classbook 1 of one codebook");
    assert_eq!(books_setup(&floor, &residue(0, 1)), None, "book 1 of one codebook");
}

#[test]
fn floor_books_name_configured_codebooks() {
    let residue = |w: &mut BitWriter| {
        w.put(0, 6).put(0, 16).put(0, 24).put(0, 24).put(0, 24).put(0, 6).put(0, 8).put(0, 3).put(0, 1);
    };
    // floor 0: order, rate, bark map size, amplitude bits and offset, one book
    let floor0 = |book: u32| {
        move |w: &mut BitWriter| {
            w.put(0, 6).put(0, 16).put(0, 8).put(0, 16).put(0, 16).put(0, 6).put(0, 8).put(0, 4).put(book, 8);
        }
    };
    assert!(books_setup(&floor0(0), &residue).is_some());
    assert_eq!(books_setup(&floor0(1), &residue), None);
    // floor 1: one partition of class 0 with one dimension and 1 subclass bit, a master book and
    // two subclass books (number plus one), then 2 range bits and one X value
    let floor1 = |master: u32, sub: u32, x: u32| {
        move |w: &mut BitWriter| {
            w.put(0, 6).put(1, 16).put(1, 5).put(0, 4).put(0, 3).put(1, 2).put(master, 8).put(sub, 8).put(0, 8);
            w.put(0, 2).put(2, 4).put(x, 2);
        }
    };
    assert!(books_setup(&floor1(0, 1, 1), &residue).is_some());
    assert!(books_setup(&floor1(0, 0, 1), &residue).is_some(), "no subclass book");
    assert_eq!(books_setup(&floor1(1, 1, 1), &residue), None, "master book 1");
    assert_eq!(books_setup(&floor1(0, 2, 1), &residue), None, "subclass book 1");
    assert_eq!(books_setup(&floor1(0, 1, 0), &residue), None, "X value equal to the implicit 0");
    assert_eq!(books_setup(&floor1(0, 1, 1), &residue).map(|m| m.long), Some(vec![false, true]));
}

#[test]
fn floor_one_x_values_are_distinct() {
    let residue = |w: &mut BitWriter| {
        w.put(0, 6).put(0, 16).put(0, 24).put(0, 24).put(0, 24).put(0, 6).put(0, 8).put(0, 3).put(0, 1);
    };
    // one partition of class 0 with two dimensions and no subclasses, 3 range bits, two X values
    let floor1 = |a: u32, b: u32| {
        move |w: &mut BitWriter| {
            w.put(0, 6).put(1, 16).put(1, 5).put(0, 4).put(1, 3).put(0, 2).put(0, 8);
            w.put(0, 2).put(3, 4).put(a, 3).put(b, 3);
        }
    };
    assert!(books_setup(&floor1(3, 5), &residue).is_some());
    assert_eq!(books_setup(&floor1(3, 3), &residue), None, "repeated X value");
    assert_eq!(books_setup(&floor1(0, 5), &residue), None, "X value equal to the implicit 0");
}

#[test]
fn a_codebook_of_no_dimensions_has_no_lookup_values() {
    let id = identification();
    for lookup in [0, 1] {
        let modes = VorbisModes::parse(&id, &setup_with(&[false, true], Codebook { dims: 0, lookup }, 0, 0));
        assert_eq!(modes.map(|m| m.long), Some(vec![false, true]), "lookup type {lookup}");
        let one = VorbisModes::parse(&id, &setup_with(&[false, true], Codebook { dims: 1, lookup }, 0, 0));
        assert_eq!(one.map(|m| m.long), Some(vec![false, true]), "lookup type {lookup}, one dimension");
    }
}

#[test]
fn lookup_values_are_the_integer_root_of_the_entries() {
    assert_eq!(lookup1_values(81, 4), 3);
    assert_eq!(lookup1_values(80, 4), 2);
    assert_eq!(lookup1_values(1 << 24, 1), 1 << 24);
    assert_eq!(lookup1_values(1 << 24, 65_535), 1);
}
