// SPDX-License-Identifier: AGPL-3.0-or-later
//! OpenHL's strict Ogg page walk (§1.4) and the page writer for canonical music.
//!
//! Pages must tile the file exactly from byte 0, each with a valid CRC, one serial number,
//! consecutive sequence numbers, BOS on the first page only and EOS on the last page only. A
//! decoder never resyncs over junk because no junk gets past this walk.

use std::borrow::Cow;

use crate::bytes::Cur;
use crate::{Deadline, Limits, Reject, Rule, crc, reject};

pub const FLAG_CONTINUED: u8 = 0x01;
pub const FLAG_BOS: u8 = 0x02;
pub const FLAG_EOS: u8 = 0x04;
/// "No packet ends on this page" granule (-1).
pub const NO_GRANULE: u64 = u64::MAX;

#[derive(Clone, Debug)]
pub struct Packet<'a> {
    pub data: Cow<'a, [u8]>,
    /// The page it starts on, and whether it starts at that page's first segment.
    pub first_page: u32,
    pub starts_page: bool,
    /// The page it ends on.
    pub last_page: u32,
}

#[derive(Clone, Debug)]
pub struct PageInfo {
    pub granule: u64,
    /// Index of the last packet that ends on this page, if any.
    pub last_packet: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct Stream<'a> {
    pub serial: u32,
    pub packets: Vec<Packet<'a>>,
    pub pages: Vec<PageInfo>,
}

pub fn walk<'a>(bytes: &'a [u8], limits: &Limits, deadline: &Deadline) -> Result<Stream<'a>, Reject> {
    let mut c = Cur::new(bytes, Rule::Truncated, "Ogg stream");
    if bytes.get(..4) != Some(b"OggS") {
        return reject(Rule::OggPage, "not an Ogg file (no OggS capture pattern at byte 0)");
    }
    let mut serial = 0u32;
    let mut packets: Vec<Packet<'a>> = Vec::new();
    let mut pages: Vec<PageInfo> = Vec::new();
    // A packet still being assembled across pages.
    let mut partial: Option<(Vec<u8>, u32, bool)> = None;
    let mut seen_eos = false;

    while !c.is_empty() {
        let index = pages.len() as u32;
        if index.is_multiple_of(64) {
            deadline.check()?;
        }
        let start = c.pos();
        if seen_eos {
            let second_bos = bytes.get(start + 5).is_some_and(|f| f & FLAG_BOS != 0);
            if bytes.get(start..start + 4) == Some(b"OggS") && second_bos {
                return reject(Rule::OggStream, "chained Ogg streams (a second BOS after EOS) are not allowed");
            }
            return reject(Rule::TrailingBytes, format!("{} bytes after the end-of-stream page", c.remaining()));
        }
        if c.arr::<4>()? != *b"OggS" {
            return reject(Rule::OggPage, format!("junk at offset {start}: pages must tile the file exactly"));
        }
        let version = c.u8()?;
        let flags = c.u8()?;
        let granule = c.u64le()?;
        let page_serial = c.u32le()?;
        let seq = c.u32le()?;
        let crc_stored = c.u32le()?;
        let nseg = c.u8()?;
        let lacing = c.take(usize::from(nseg))?;
        let body_len: usize = lacing.iter().map(|&l| usize::from(l)).sum();
        let body = c.take(body_len)?;
        if version != 0 {
            return reject(Rule::OggPage, format!("page {index}: stream structure version {version}"));
        }
        if flags & !(FLAG_CONTINUED | FLAG_BOS | FLAG_EOS) != 0 {
            return reject(Rule::OggPage, format!("page {index}: unknown header flags {flags:#04x}"));
        }
        let page = bytes.get(start..c.pos()).unwrap_or(&[]);
        let computed = crc::ogg(&[page.get(..22).unwrap_or(&[]), &[0; 4], page.get(26..).unwrap_or(&[])]);
        if computed != crc_stored {
            return reject(Rule::OggCrc, format!("page {index} at offset {start} has a bad CRC"));
        }
        if index == 0 {
            if flags & FLAG_BOS == 0 {
                return reject(Rule::OggStream, "first page is not a beginning-of-stream page");
            }
            serial = page_serial;
        } else {
            if flags & FLAG_BOS != 0 {
                return reject(Rule::OggStream, format!("page {index} starts a second logical stream (multiplexed or chained Ogg)"));
            }
            if page_serial != serial {
                return reject(Rule::OggStream, format!("page {index} has serial {page_serial:#x}, the stream is {serial:#x}: one stream only"));
            }
        }
        if seq != index {
            return reject(Rule::OggPage, format!("page {index} has sequence number {seq} (pages lost or reordered)"));
        }
        if (flags & FLAG_CONTINUED != 0) != partial.is_some() {
            return reject(Rule::OggPage, format!("page {index}: continuation flag does not match the previous page"));
        }
        seen_eos = flags & FLAG_EOS != 0;

        let mut last_packet = None;
        let mut off = 0usize;
        let mut seg_start = 0usize;
        let mut starts_here = partial.is_none();
        for &l in lacing {
            off += usize::from(l);
            if l == 255 {
                continue;
            }
            let piece = body.get(seg_start..off).unwrap_or(&[]);
            let packet = match partial.take() {
                Some((mut buf, first, starts)) => {
                    if buf.len() + piece.len() > limits.ogg_packet_max {
                        return reject(Rule::OggPacketSize, format!("packet {} is over {} bytes", packets.len(), limits.ogg_packet_max));
                    }
                    buf.extend_from_slice(piece);
                    Packet { data: Cow::Owned(buf), first_page: first, starts_page: starts, last_page: index }
                }
                None => {
                    if piece.len() > limits.ogg_packet_max {
                        return reject(Rule::OggPacketSize, format!("packet {} is over {} bytes", packets.len(), limits.ogg_packet_max));
                    }
                    Packet { data: Cow::Borrowed(piece), first_page: index, starts_page: starts_here, last_page: index }
                }
            };
            packets.push(packet);
            last_packet = Some(packets.len() - 1);
            seg_start = off;
            starts_here = false;
        }
        if seg_start < body.len() {
            let piece = body.get(seg_start..).unwrap_or(&[]);
            match &mut partial {
                Some((buf, _, _)) => {
                    if buf.len() + piece.len() > limits.ogg_packet_max {
                        return reject(Rule::OggPacketSize, format!("packet {} is over {} bytes", packets.len(), limits.ogg_packet_max));
                    }
                    buf.extend_from_slice(piece);
                }
                None => {
                    if piece.len() > limits.ogg_packet_max {
                        return reject(Rule::OggPacketSize, format!("packet {} is over {} bytes", packets.len(), limits.ogg_packet_max));
                    }
                    partial = Some((piece.to_vec(), index, starts_here));
                }
            }
        }
        if last_packet.is_none() && granule != NO_GRANULE {
            return reject(Rule::OggPage, format!("page {index}: no packet ends here but the granule is not -1"));
        }
        if last_packet.is_some() && granule == NO_GRANULE {
            return reject(Rule::OggPage, format!("page {index}: a packet ends here but the granule is -1"));
        }
        pages.push(PageInfo { granule, last_packet });
    }
    if !seen_eos {
        return reject(Rule::OggStream, "the last page is not an end-of-stream page");
    }
    if partial.is_some() {
        return reject(Rule::Truncated, "the stream ends inside a packet");
    }
    Ok(Stream { serial, packets, pages })
}

/// Writes pages: lacing values are added one at a time and a page is closed before it would
/// exceed 255 segments, or before a packet once its body reaches 4 KiB. Deterministic.
pub(crate) struct PageWriter {
    out: Vec<u8>,
    serial: u32,
    seq: u32,
    seg: Vec<u8>,
    body: Vec<u8>,
    granule: u64,
    continued: bool,
    in_packet: bool,
}

impl PageWriter {
    pub fn new(serial: u32, capacity: usize) -> PageWriter {
        PageWriter {
            out: Vec::with_capacity(capacity),
            serial,
            seq: 0,
            seg: Vec::with_capacity(255),
            body: Vec::new(),
            granule: NO_GRANULE,
            continued: false,
            in_packet: false,
        }
    }

    /// Adds one packet; `granule` is the stream position after it.
    pub fn packet(&mut self, data: &[u8], granule: u64) {
        // Closing full pages lazily keeps the last packet on the page `finish` marks EOS.
        if self.body.len() >= 4096 {
            self.flush(false);
        }
        let mut rest = data;
        loop {
            if self.seg.len() == 255 {
                self.flush(false);
                self.continued = self.in_packet;
            }
            self.in_packet = true;
            let n = rest.len().min(255);
            self.seg.push(n as u8);
            let (head, tail) = rest.split_at(n);
            self.body.extend_from_slice(head);
            rest = tail;
            if n < 255 {
                break;
            }
        }
        self.in_packet = false;
        self.granule = granule;
    }

    /// Closes the current page (if it has segments); `eos` marks the stream's last page.
    pub fn flush(&mut self, eos: bool) {
        if self.seg.is_empty() {
            return;
        }
        let mut flags = 0u8;
        if self.continued {
            flags |= FLAG_CONTINUED;
        }
        if self.seq == 0 {
            flags |= FLAG_BOS;
        }
        if eos {
            flags |= FLAG_EOS;
        }
        let start = self.out.len();
        self.out.extend_from_slice(b"OggS");
        self.out.push(0);
        self.out.push(flags);
        self.out.extend_from_slice(&self.granule.to_le_bytes());
        self.out.extend_from_slice(&self.serial.to_le_bytes());
        self.out.extend_from_slice(&self.seq.to_le_bytes());
        self.out.extend_from_slice(&[0; 4]);
        self.out.push(self.seg.len() as u8);
        self.out.extend_from_slice(&self.seg);
        self.out.extend_from_slice(&self.body);
        let crc = crc::ogg(&[self.out.get(start..).unwrap_or(&[])]);
        if let Some(slot) = self.out.get_mut(start + 22..start + 26) {
            slot.copy_from_slice(&crc.to_le_bytes());
        }
        self.seq += 1;
        self.seg.clear();
        self.body.clear();
        self.granule = NO_GRANULE;
        self.continued = false;
    }

    pub fn finish(mut self) -> Vec<u8> {
        self.flush(true);
        self.out
    }
}
