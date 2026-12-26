//! The order in which an MP4's H.264 pictures are shown when the file leaves it out
//! ([`order_pictures`]).

use filmcraft_isobmff::{CodecConfig, Sample, Track};

use crate::CodecError;

/// How many pictures at the start of a track are looked at to tell whether its stream reorders.
pub(crate) const REORDER_PROBE: usize = 300;

/// The longest stretch of a file whose pictures are put in order ([`order_pictures`]). The web build
/// reads from a bounded cache and starts the open again whenever a read has to be fetched: over a
/// longer stretch the start is gone before the end is there, and the file would never open.
pub(crate) const ORDER_SPAN: u64 = if cfg!(target_arch = "wasm32") { 256 << 20 } else { u64::MAX };

/// Give the pictures of an H.264 track that has no composition offsets their presentation times,
/// and tell whether that moved any (upstream FilmCraft #7069).
///
/// B-frames are stored after the later picture they refer to, and a track says when each is shown
/// by its composition offsets. Some writers leave those out: every time is then a decode time, and
/// the pictures would be shown in the order they are stored in. The order they are meant to be
/// shown in is in the stream (the picture order counts, as for AVI, which has no times at all):
/// they get the track's times in that order. A track whose times already go back somewhere has
/// composition offsets and is left as it is, and so is one whose pictures can't be told apart.
/// Times that only repeat (samples of no duration) say nothing about the order. Pictures spread
/// over more than `span` bytes keep the order they are stored in ([`ORDER_SPAN`]).
pub(crate) fn order_pictures(t: &mut Track, held: usize, bytes: &crate::Src, span: u64) -> crate::Result<bool> {
    use filmcraft_h264::params::Sps;
    let Some(samples) = t.samples.get(..held).filter(|s| s.len() > 1) else { return Ok(false) };
    let description = samples.first().map(|s| s.description_index);
    if samples.windows(2).any(|w| w[1].pts < w[0].pts) || samples.iter().any(|s| Some(s.description_index) != description) {
        return Ok(false);
    }
    // (the entry the decoder is made from)
    let Some(CodecConfig::Avc(avc)) = t.entries.first().map(|e| &e.codec) else { return Ok(false) };
    // Most tracks without offsets have no B-frames, and most of their streams say so.
    let may_reorder = |sps: &Vec<u8>| {
        let sps = sps.get(1..).and_then(|s| Sps::parse(&filmcraft_bitstream::unescape_rbsp(s)).ok());
        sps.is_none_or(|s| s.pic_order_cnt_type == 0 && s.max_num_reorder_frames() > 0)
    };
    if !avc.sps.is_empty() && !avc.sps.iter().any(may_reorder) {
        return Ok(false);
    }
    let sets = avc.sps.iter().chain(&avc.pps);
    let ranks = |n: usize| -> crate::Result<Option<Vec<i64>>> {
        let mut fetching = None;
        let heads = samples.iter().take(n).enumerate().map_while(|(i, s)| {
            let mut au = Vec::new();
            for set in sets.clone().filter(|_| i == 0) {
                push_annexb(&mut au, set);
            }
            match push_slice_head(&mut au, bytes, s, avc.length_size.into()) {
                // still being fetched: the open fails and is tried again
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    fetching = Some(CodecError::Container(e.to_string()));
                    None
                }
                _ => Some(au),
            }
        });
        let ranks = crate::mxf::avc_presentation_order(heads);
        fetching.map_or(Ok(ranks), Err)
    };
    let reorders = |r: &[i64]| r.windows(2).any(|w| w[1] < w[0]);
    if !ranks(REORDER_PROBE)?.is_some_and(|r| reorders(&r)) {
        return Ok(false);
    }
    let ends = |s: &Sample| s.offset.saturating_add(u64::from(s.size));
    let stretch = samples.iter().map(ends).max().unwrap_or(0).saturating_sub(samples.iter().map(|s| s.offset).min().unwrap_or(0));
    if stretch > span {
        log::warn!("track {}: too long to put its B-frames in order here ({stretch} bytes); they show in stored order", t.id);
        return Ok(false);
    }
    let Some(ranks) = ranks(held)? else { return Ok(false) };
    let times: Vec<(i64, u32)> = samples.iter().map(|s| (s.pts, s.duration)).collect();
    for (s, rank) in t.samples.iter_mut().zip(ranks) {
        if let Some(&(pts, duration)) = usize::try_from(rank).ok().and_then(|r| times.get(r)) {
            (s.pts, s.duration) = (pts, duration);
        }
    }
    Ok(true)
}

fn push_annexb(au: &mut Vec<u8>, nal: &[u8]) {
    au.extend_from_slice(&[0, 0, 0, 1]);
    au.extend_from_slice(nal);
}

/// Append to `au`, as Annex B, the NAL units of sample `s` up to the start of its first slice, which
/// holds the slice header. A little of the sample is read, and more only when other units (user
/// data, captions) push the slice further back.
fn push_slice_head(au: &mut Vec<u8>, bytes: &crate::Src, s: &Sample, length_size: usize) -> std::io::Result<()> {
    /// Longer than a slice header gets.
    const SLICE_HEAD: usize = 512;
    let start = au.len();
    for max in [1 << 10, 64 << 10] {
        au.truncate(start);
        let head = filmcraft_media::reader::read_range(&*bytes.0, s.offset, (s.size as usize).min(max))?;
        let mut rest = head.as_slice();
        while let Some((prefix, after)) = rest.split_at_checked(length_size).filter(|(p, _)| !p.is_empty()) {
            let len = prefix.iter().fold(0usize, |a, &b| (a << 8) | usize::from(b));
            let (nal, next) = after.split_at_checked(len).unwrap_or((after, &[]));
            rest = next;
            if nal.first().is_some_and(|h| matches!(h & 0x1f, 1 | 5)) {
                push_annexb(au, nal.get(..SLICE_HEAD).unwrap_or(nal));
                if nal.len() >= len.min(SLICE_HEAD) {
                    return Ok(());
                }
            } else if !nal.is_empty() {
                push_annexb(au, nal);
            }
        }
        if head.len() < max {
            break;
        }
    }
    Ok(())
}
