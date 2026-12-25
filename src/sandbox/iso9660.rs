// SPDX-License-Identifier: GPL-2.0-or-later

//! Minimal pure-Rust ISO 9660 (ECMA-119) + Rock Ridge (`SP`/`NM`) image
//! builder for QEMU `NoCloud` cloud-init seeds (`cidata` volume).

use anyhow::{Result, anyhow};
use std::collections::HashSet;

const SECTOR_SIZE: usize = 2048;
const PVD_SECTOR: u32 = 16;
const L_PATH_SECTOR: u32 = 18;
const M_PATH_SECTOR: u32 = 19;
const ROOT_DIR_SECTOR: u32 = 20;
const FIRST_DATA_SECTOR: u32 = 21;

#[derive(Clone)]
struct IsoFileSpec<'a> {
    short_id: String,
    long_name: &'a str,
    data: &'a [u8],
    lba: u32,
}

fn write_byte(dst: &mut [u8], off: usize, val: u8) -> Result<()> {
    let slot = dst
        .get_mut(off)
        .ok_or_else(|| anyhow!("ISO 9660 byte write out of bounds at offset {off}"))?;
    *slot = val;
    Ok(())
}

fn write_slice(dst: &mut [u8], off: usize, src: &[u8]) -> Result<()> {
    let end = off
        .checked_add(src.len())
        .ok_or_else(|| anyhow!("ISO 9660 slice offset overflow at {off}"))?;
    let slot = dst
        .get_mut(off..end)
        .ok_or_else(|| anyhow!("ISO 9660 slice write out of bounds at {off}..{end}"))?;
    slot.copy_from_slice(src);
    Ok(())
}

fn fill_slice(dst: &mut [u8], start: usize, end: usize, val: u8) -> Result<()> {
    let slot = dst
        .get_mut(start..end)
        .ok_or_else(|| anyhow!("ISO 9660 fill out of bounds at {start}..{end}"))?;
    slot.fill(val);
    Ok(())
}

fn write_u16_both(dst: &mut [u8], off: usize, val: u16) -> Result<()> {
    write_slice(dst, off, &val.to_le_bytes())?;
    write_slice(dst, off + 2, &val.to_be_bytes())
}

fn write_u32_both(dst: &mut [u8], off: usize, val: u32) -> Result<()> {
    write_slice(dst, off, &val.to_le_bytes())?;
    write_slice(dst, off + 4, &val.to_be_bytes())
}

fn write_ascii_padded(dst: &mut [u8], start: usize, end: usize, text: &str) -> Result<()> {
    let slot = dst
        .get_mut(start..end)
        .ok_or_else(|| anyhow!("ISO 9660 padded field out of bounds at {start}..{end}"))?;
    slot.fill(b' ');
    let bytes = text.as_bytes();
    let n = bytes.len().min(slot.len());
    if let (Some(dst_prefix), Some(src_prefix)) = (slot.get_mut(..n), bytes.get(..n)) {
        dst_prefix.copy_from_slice(src_prefix);
    }
    Ok(())
}

fn make_short_id(long_name: &str, used: &mut HashSet<String>) -> String {
    let mut base: String = long_name
        .chars()
        .filter_map(|c| {
            if c.is_ascii_alphanumeric() {
                Some(c.to_ascii_uppercase())
            } else if c == '_' || c == '-' {
                Some('_')
            } else {
                None
            }
        })
        .take(8)
        .collect();
    if base.is_empty() {
        base = "FILE".to_string();
    }

    let mut candidate = format!("{base}.;1");
    let mut seq = 1usize;
    while used.contains(&candidate) {
        let suffix = format!("{seq}");
        let prefix_len = 8usize.saturating_sub(suffix.len());
        let prefix: String = base.chars().take(prefix_len).collect();
        candidate = format!("{prefix}{suffix}.;1");
        seq += 1;
    }
    used.insert(candidate.clone());
    candidate
}

fn build_dir_record(
    extent_lba: u32,
    data_len: u32,
    is_dir: bool,
    file_id: &[u8],
    system_use: &[u8],
) -> Result<Vec<u8>> {
    let fi_pad = usize::from(file_id.len().is_multiple_of(2));
    let raw_len = 33usize + file_id.len() + fi_pad + system_use.len();
    let total_len = raw_len + usize::from(!raw_len.is_multiple_of(2));
    if total_len > u8::MAX as usize {
        return Err(anyhow!(
            "ISO 9660 directory entry exceeds 255-byte limit (filename too long)"
        ));
    }

    let mut rec = vec![0u8; total_len];
    write_byte(&mut rec, 0, total_len as u8)?;
    write_byte(&mut rec, 1, 0)?; // Extended attribute record length
    write_u32_both(&mut rec, 2, extent_lba)?;
    write_u32_both(&mut rec, 10, data_len)?;
    // Recording date/time (2026-12-01 00:00:00 UTC)
    write_slice(&mut rec, 18, &[126, 12, 1, 0, 0, 0, 0])?;
    write_byte(&mut rec, 25, if is_dir { 0x02 } else { 0x00 })?;
    write_byte(&mut rec, 26, 0)?; // File unit size
    write_byte(&mut rec, 27, 0)?; // Interleave gap size
    write_u16_both(&mut rec, 28, 1)?; // Volume sequence number
    write_byte(&mut rec, 32, file_id.len() as u8)?;
    write_slice(&mut rec, 33, file_id)?;
    let su_start = 33 + file_id.len() + fi_pad;
    write_slice(&mut rec, su_start, system_use)?;
    Ok(rec)
}

/// Build an ECMA-119 ISO 9660 image with Rock Ridge (`SP`/`NM`) filenames in the
/// root directory, suitable as a `NoCloud` (`cidata`) cloud-init seed ISO.
pub(crate) fn build_nocloud_iso(volume_id: &str, files: &[(&str, &[u8])]) -> Result<Vec<u8>> {
    let vol_clean = volume_id.trim();
    if vol_clean.is_empty() || vol_clean.len() > 32 {
        return Err(anyhow!(
            "Invalid ISO 9660 volume id '{volume_id}': expected 1..=32 ASCII bytes"
        ));
    }
    if !vol_clean
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b' '))
    {
        return Err(anyhow!("Invalid ISO 9660 volume id '{volume_id}'"));
    }

    let mut used_short = HashSet::new();
    let mut specs: Vec<IsoFileSpec<'_>> = Vec::with_capacity(files.len());
    let mut next_lba = FIRST_DATA_SECTOR;

    for &(name, data) in files {
        if name.is_empty() || name.len() > 180 || name.contains('/') || name.contains('\0') {
            return Err(anyhow!("Invalid ISO 9660 entry name '{name}'"));
        }
        let len_u32 = u32::try_from(data.len())
            .map_err(|_| anyhow!("ISO 9660 file '{name}' exceeds 4 GiB limit"))?;
        let short_id = make_short_id(name, &mut used_short);
        let lba = next_lba;
        let sectors = len_u32.div_ceil(SECTOR_SIZE as u32).max(1);
        next_lba = next_lba
            .checked_add(sectors)
            .ok_or_else(|| anyhow!("ISO 9660 image sector overflow"))?;
        specs.push(IsoFileSpec {
            short_id,
            long_name: name,
            data,
            lba,
        });
    }

    // ECMA-119 requires directory entries sorted lexically by short File Identifier.
    specs.sort_by(|a, b| a.short_id.cmp(&b.short_id));

    let total_sectors = next_lba;
    let mut image = vec![0u8; total_sectors as usize * SECTOR_SIZE];

    // Build Root Directory (Sector 20) first so PVD root record matches cleanly.
    // FreeBSD's cd9660 requires a Rock Ridge ER entry alongside SP to enable NM.
    let dot_su = [
        b'S', b'P', 7, 1, 0xBE, 0xEF, 0, b'E', b'R', 18, 1, 10, 0, 0, 1, b'I', b'E', b'E', b'E',
        b'_', b'P', b'1', b'2', b'8', b'2',
    ];
    let dot_rec = build_dir_record(ROOT_DIR_SECTOR, SECTOR_SIZE as u32, true, &[0x00], &dot_su)?;
    let dotdot_rec = build_dir_record(ROOT_DIR_SECTOR, SECTOR_SIZE as u32, true, &[0x01], &[])?;

    let root_off = ROOT_DIR_SECTOR as usize * SECTOR_SIZE;
    let mut cursor = 0usize;
    let mut push_root = |rec: &[u8]| -> Result<()> {
        if cursor + rec.len() > SECTOR_SIZE {
            return Err(anyhow!(
                "ISO 9660 root directory exceeded single 2048-byte sector"
            ));
        }
        write_slice(&mut image, root_off + cursor, rec)?;
        cursor += rec.len();
        Ok(())
    };
    push_root(&dot_rec)?;
    push_root(&dotdot_rec)?;

    for spec in &specs {
        let mut nm = Vec::with_capacity(5 + spec.long_name.len());
        nm.extend_from_slice(b"NM");
        nm.push((5 + spec.long_name.len()) as u8);
        nm.push(1);
        nm.push(0); // flags = 0 (complete name in this NM record)
        nm.extend_from_slice(spec.long_name.as_bytes());
        let len_u32 = spec.data.len() as u32;
        let rec = build_dir_record(spec.lba, len_u32, false, spec.short_id.as_bytes(), &nm)?;
        push_root(&rec)?;
    }

    // Sector 16: Primary Volume Descriptor (PVD).
    let pvd_off = PVD_SECTOR as usize * SECTOR_SIZE;
    let pvd = image
        .get_mut(pvd_off..pvd_off + SECTOR_SIZE)
        .ok_or_else(|| anyhow!("ISO 9660 image too small for PVD sector"))?;
    write_byte(pvd, 0, 1)?; // PVD type
    write_slice(pvd, 1, b"CD001")?;
    write_byte(pvd, 6, 1)?; // Version
    write_ascii_padded(pvd, 8, 40, "LINUX")?;
    write_ascii_padded(pvd, 40, 72, vol_clean)?;
    write_u32_both(pvd, 80, total_sectors)?;
    write_u16_both(pvd, 120, 1)?; // Volume Set Size
    write_u16_both(pvd, 124, 1)?; // Volume Sequence Number
    write_u16_both(pvd, 128, SECTOR_SIZE as u16)?; // Logical Block Size
    write_u32_both(pvd, 132, 10)?; // Path Table Size (root only)
    write_slice(pvd, 140, &L_PATH_SECTOR.to_le_bytes())?;
    write_slice(pvd, 148, &M_PATH_SECTOR.to_be_bytes())?;
    // Root directory entry inside PVD must be exactly 34 bytes without SUSP extensions.
    let pvd_root = build_dir_record(ROOT_DIR_SECTOR, SECTOR_SIZE as u32, true, &[0x00], &[])?;
    debug_assert_eq!(pvd_root.len(), 34);
    write_slice(pvd, 156, &pvd_root)?;
    for (start, end) in [
        (190, 318),
        (318, 446),
        (446, 574),
        (574, 702),
        (702, 739),
        (739, 776),
        (776, 813),
    ] {
        fill_slice(pvd, start, end, b' ')?;
    }
    for ts_off in [813, 830] {
        write_slice(pvd, ts_off, b"2026120100000000")?;
        write_byte(pvd, ts_off + 16, 0)?;
    }
    for ts_off in [847, 864] {
        write_slice(pvd, ts_off, b"0000000000000000")?;
        write_byte(pvd, ts_off + 16, 0)?;
    }
    write_byte(pvd, 881, 1)?; // File Structure Version

    // Sector 17: Volume Descriptor Set Terminator.
    let term_off = (PVD_SECTOR as usize + 1) * SECTOR_SIZE;
    write_byte(&mut image, term_off, 255)?;
    write_slice(&mut image, term_off + 1, b"CD001")?;
    write_byte(&mut image, term_off + 6, 1)?;

    // Sector 18: Type-L Path Table (single root entry).
    let l_off = L_PATH_SECTOR as usize * SECTOR_SIZE;
    write_byte(&mut image, l_off, 1)?; // len_di
    write_slice(&mut image, l_off + 2, &ROOT_DIR_SECTOR.to_le_bytes())?;
    write_slice(&mut image, l_off + 6, &1u16.to_le_bytes())?;

    // Sector 19: Type-M Path Table (single root entry).
    let m_off = M_PATH_SECTOR as usize * SECTOR_SIZE;
    write_byte(&mut image, m_off, 1)?;
    write_slice(&mut image, m_off + 2, &ROOT_DIR_SECTOR.to_be_bytes())?;
    write_slice(&mut image, m_off + 6, &1u16.to_be_bytes())?;

    // Copy file payloads to their assigned sectors.
    for spec in &specs {
        let off = spec.lba as usize * SECTOR_SIZE;
        write_slice(&mut image, off, spec.data)?;
    }

    Ok(image)
}

#[cfg(test)]
#[path = "../../tests/unit/sandbox_iso9660.rs"]
mod tests;
