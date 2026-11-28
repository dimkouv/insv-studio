//! Lossless trimming: cut a frame range out of an `.insv` without re-encoding,
//! producing a file that looks like it came from the camera.
//!
//! The cut starts at the keyframe at or before the requested start (HEVC can
//! only be cut on keyframes without re-encoding; they are 2 s apart on the
//! X5) and may end on any frame. The MP4 structure is mirrored box for box,
//! and the trailer is rebuilt with IMU and exposure records trimmed to the
//! same margins the camera uses, and timing fields in the metadata updated.

use std::{
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};

use crate::{
    Insv, Result, bad,
    mp4::{Track, be32, boxes, child},
    mp4w::{SampleTable, boxed, put_be, rebuild_children},
    pb::{self, Replacement},
    trailer::{ID_EXPOSURE_0, ID_EXPOSURE_1, ID_IMU, ID_METADATA},
};

const IMU_SAMPLE_LEN: usize = 20;
const EXPOSURE_LEN: usize = 16;
const WRITE_BUFFER: usize = 8 << 20;

#[derive(Debug, Clone)]
pub struct TrimOutput {
    pub path: PathBuf,
    /// Actual frame range written (start snapped back to a keyframe).
    pub start_frame: usize,
    pub end_frame: usize,
    pub bytes: u64,
}

/// First frame a cut requested at `frame` will actually start on.
pub fn snapped_start(file: &Insv, frame: usize) -> usize {
    file.video_tracks().map(|t| t.keyframe_before(frame)).min().unwrap_or(0)
}

/// Writes frames `[start_frame, end_frame)` of `file` to a new `.insv` in `out_dir`.
pub fn trim(file: &Insv, start_frame: usize, end_frame: usize, out_dir: &Path) -> Result<TrimOutput> {
    let video: Vec<usize> = (0..file.tracks.len()).filter(|&i| file.tracks[i].handler == *b"vide").collect();
    let Some(&lens0) = video.first() else { return bad("no video tracks") };
    let count = video.iter().map(|&i| file.tracks[i].samples.len()).min().unwrap_or(0);
    let end = end_frame.min(count);
    let start = snapped_start(file, start_frame);
    if start >= end {
        return bad(format!("empty frame range {start_frame}..{end_frame}"));
    }

    // Time window, from the first lens track.
    let t = &file.tracks[lens0];
    let t0 = t.samples[start].dts as f64 / t.timescale as f64;
    let t1 = t.samples.get(end).map_or(t.duration, |s| s.dts) as f64 / t.timescale as f64;
    let selected: Vec<Vec<usize>> = file
        .tracks
        .iter()
        .enumerate()
        .map(|(i, tr)| {
            if video.contains(&i) {
                (start..end).collect()
            } else {
                let ts = tr.timescale as f64;
                (0..tr.samples.len()).filter(|&k| (t0..t1).contains(&(tr.samples[k].dts as f64 / ts))).collect()
            }
        })
        .collect();

    // Layout: ftyp, [wide], mdat, moov, inst. Samples keep the camera's interleaving.
    let bytes = file.bytes();
    let ftyp = boxes(bytes).find(|(k, _)| k == b"ftyp").map(|(_, p)| boxed(b"ftyp", p)).unwrap_or_default();
    let mut order: Vec<(usize, usize)> = selected.iter().enumerate().flat_map(|(tr, ks)| ks.iter().map(move |&k| (tr, k))).collect();
    order.sort_by_key(|&(tr, k)| file.tracks[tr].samples[k].offset);
    let data_len: u64 = order.iter().map(|&(tr, k)| file.tracks[tr].samples[k].size as u64).sum();
    let data_start = ftyp.len() as u64 + 16;

    let mut tables: Vec<SampleTable> = file.tracks.iter().map(|_| SampleTable::default()).collect();
    let mut offset = data_start;
    let mut new_offsets: Vec<Vec<u64>> = selected.iter().map(|ks| vec![0; ks.len()]).collect();
    let positions: Vec<std::collections::HashMap<usize, usize>> =
        selected.iter().map(|ks| ks.iter().enumerate().map(|(p, &k)| (k, p)).collect()).collect();
    for &(tr, k) in &order {
        new_offsets[tr][positions[tr][&k]] = offset;
        offset += file.tracks[tr].samples[k].size as u64;
    }
    for (tr, ks) in selected.iter().enumerate() {
        tables[tr] = sample_table(&file.tracks[tr], ks, std::mem::take(&mut new_offsets[tr]));
    }

    let Some(moov) = boxes(bytes).find(|(k, _)| k == b"moov").map(|(_, p)| p) else { return bad("no moov box") };
    let moov = boxed(b"moov", &rebuild_moov(moov, &file.tracks, &tables));
    let trailer_start = data_start + data_len + moov.len() as u64 + 8;

    // Trailer.
    let name = output_name(file, start, out_dir);
    let trailer = rebuild_trailer(file, start, end, trailer_start, &tables[lens0], &name)?;

    std::fs::create_dir_all(out_dir)?;
    let path = out_dir.join(&name);
    let (tmp, out) = crate::create_partial(&path)?;
    {
        let mut w = BufWriter::with_capacity(WRITE_BUFFER, out);
        w.write_all(&ftyp)?;
        if data_len + 8 <= u32::MAX as u64 {
            w.write_all(&boxed(b"wide", &[]))?;
            w.write_all(&(data_len as u32 + 8).to_be_bytes())?;
            w.write_all(b"mdat")?;
        } else {
            w.write_all(&1u32.to_be_bytes())?;
            w.write_all(b"mdat")?;
            w.write_all(&(data_len + 16).to_be_bytes())?;
        }
        for &(tr, k) in &order {
            let s = &file.tracks[tr].samples[k];
            w.write_all(&bytes[s.offset as usize..][..s.size as usize])?;
        }
        w.write_all(&moov)?;
        w.write_all(&(trailer.len() as u32 + 8).to_be_bytes())?;
        w.write_all(b"inst")?;
        w.write_all(&trailer)?;
        w.into_inner().map_err(|e| e.into_error())?.sync_all()?;
    }
    std::fs::rename(&tmp, &path)?;
    let bytes = std::fs::metadata(&path)?.len();
    Ok(TrimOutput { path, start_frame: start, end_frame: end, bytes })
}

fn sample_table(track: &Track, keep: &[usize], offsets: Vec<u64>) -> SampleTable {
    let s = &track.samples;
    let duration = |k: usize| {
        let next = s.get(k + 1).map_or(track.duration.max(s[k].dts), |n| n.dts);
        (next - s[k].dts) as u32
    };
    let has_ctts = s.iter().any(|x| x.cts_offset != 0);
    let all_sync = s.iter().all(|x| x.keyframe);
    SampleTable {
        sizes: keep.iter().map(|&k| s[k].size).collect(),
        offsets,
        durations: keep.iter().map(|&k| duration(k)).collect(),
        cts_offsets: has_ctts.then(|| keep.iter().map(|&k| s[k].cts_offset).collect()),
        sync: (!all_sync).then(|| keep.iter().enumerate().filter(|&(_, &k)| s[k].keyframe).map(|(i, _)| i as u32 + 1).collect()),
    }
}

fn rebuild_moov(moov: &[u8], tracks: &[Track], tables: &[SampleTable]) -> Vec<u8> {
    let movie_timescale = child(moov, b"mvhd").map_or(1000, |m| be32(m, if m[0] == 1 { 20 } else { 12 })) as u64;
    let movie_duration = |tr: usize| tables[tr].duration() * movie_timescale / tracks[tr].timescale.max(1) as u64;
    let total = (0..tracks.len()).map(movie_duration).max().unwrap_or(0);

    let mut trak_index = 0;
    rebuild_children(moov, |kind, payload| match kind {
        b"mvhd" => Some(with_duration(payload, 16, 24, total)),
        b"trak" => {
            let tr = trak_index;
            trak_index += 1;
            Some(rebuild_children(payload, |kind, payload| match kind {
                b"tkhd" => Some(with_duration(payload, 20, 28, movie_duration(tr))),
                b"edts" => Some(rebuild_children(payload, |kind, elst| {
                    (kind == b"elst" && be32(elst, 4) == 1).then(|| {
                        let mut e = elst.to_vec();
                        let width = if e[0] == 1 { 8 } else { 4 };
                        put_be(&mut e, 8, width, movie_duration(tr));
                        e
                    })
                })),
                b"mdia" => Some(rebuild_children(payload, |kind, payload| match kind {
                    b"mdhd" => Some(with_duration(payload, 16, 24, tables[tr].duration())),
                    b"minf" => Some(rebuild_children(payload, |kind, stbl| {
                        (kind == b"stbl").then(|| {
                            let mut out = child(stbl, b"stsd").map(|d| boxed(b"stsd", d)).unwrap_or_default();
                            out.extend(tables[tr].boxes());
                            out
                        })
                    })),
                    _ => None,
                })),
                _ => None,
            }))
        }
        _ => None,
    })
}

/// Copy of a full box payload with its duration field replaced (v0 / v1 offsets).
fn with_duration(payload: &[u8], v0_at: usize, v1_at: usize, duration: u64) -> Vec<u8> {
    let mut p = payload.to_vec();
    if p[0] == 1 {
        put_be(&mut p, v1_at, 8, duration);
    } else {
        put_be(&mut p, v0_at, 4, duration.min(u32::MAX as u64));
    }
    p
}

fn rebuild_trailer(file: &Insv, start: usize, end: usize, trailer_start: u64, video: &SampleTable, name: &str) -> Result<Vec<u8>> {
    let meta = &file.meta;
    let (Some(old_first), Some(old_last)) = (meta.first_frame_us, meta.last_frame_us) else {
        return bad("metadata lacks frame timestamps");
    };
    let old_count = meta.frame_count.unwrap_or(1).max(1);
    let new_count = (end - start) as u64;
    let exposures0 = file.exposures(0)?;
    let preroll0 = exposures0.iter().take_while(|e| e.t_us < old_first).count();
    let new_first = exposures0.get(preroll0 + start).map_or(old_first + (start as u64 * (old_last - old_first)) / old_count, |e| e.t_us);
    let new_last = new_first + (old_last - old_first) * new_count / old_count;
    let shift_us = new_first as i64 - old_first as i64;
    let shift_ms = shift_us.div_euclid(1000);
    let video_track = file.video_tracks().next().unwrap();
    let duration_ms = video.duration() * 1000 / video_track.timescale.max(1) as u64;

    let imu = file.record(ID_IMU).unwrap_or_default();
    let imu_samples = imu.as_chunks::<IMU_SAMPLE_LEN>().0;
    let (imu_first, imu_last) = match (imu_samples.first(), imu_samples.last()) {
        (Some(a), Some(b)) => (crate::u64_le(a, 0), crate::u64_le(b, 0)),
        _ => (old_first, old_last),
    };
    let imu_from = new_first.saturating_sub(old_first.saturating_sub(imu_first));
    let imu_to = new_last + imu_last.saturating_sub(old_last);
    let new_imu: Vec<u8> = imu_samples.iter().filter(|s| (imu_from..=imu_to).contains(&crate::u64_le(&s[..], 0))).flatten().copied().collect();

    let trim_exposures = |id: u8| -> Option<Vec<u8>> {
        let raw = file.record(id)?;
        let n = raw.len() / EXPOSURE_LEN;
        let preroll = raw.as_chunks::<EXPOSURE_LEN>().0.iter().take_while(|e| crate::u64_le(&e[..], 0) < old_first).count();
        let tail = n.saturating_sub(preroll + old_count as usize);
        let keep = start..(start + preroll + new_count as usize + tail).min(n);
        Some(raw[keep.start * EXPOSURE_LEN..keep.end * EXPOSURE_LEN].to_vec())
    };

    let metadata = pb::rewrite(file.record(ID_METADATA).unwrap_or_default(), |field, value| match field {
        7 => value.as_u64().map(|v| Replacement::Varint(shift_datetime(v, shift_us.div_euclid(1_000_000)))),
        9 => Some(Replacement::Varint(trailer_start)),
        24 if value.as_u64() == Some(old_first) => Some(Replacement::Varint(new_first)),
        36 => value.as_u64().map(|v| Replacement::Varint((v as i64 + shift_ms) as u64)),
        93 => Some(Replacement::Varint(duration_ms)),
        26 => value.as_bytes().and_then(|b| {
            pb::rewrite(b, |f, v| {
                (f == 3).then(|| {
                    let old = v.as_str().unwrap_or_default();
                    let dir = old.rsplit_once('/').map_or("", |(d, _)| d);
                    Replacement::Bytes(format!("{dir}/{name}").into_bytes())
                })
            })
            .ok()
            .map(Replacement::Bytes)
        }),
        98 => value.as_bytes().and_then(|b| {
            let fields = pb::fields(b).ok()?;
            let get = |n| pb::get(&fields, n).and_then(|v| v.as_u64());
            let (first_ms, last_ms) = (get(3)?, get(4)?);
            let new_first_ms = (first_ms as i64 + shift_ms) as u64;
            let new_last_ms = new_first_ms + (last_ms - first_ms) * new_count / old_count;
            pb::rewrite(b, |f, _| match f {
                1 => Some(Replacement::Varint(new_first)),
                2 => Some(Replacement::Varint(new_last)),
                3 => Some(Replacement::Varint(new_first_ms)),
                4 => Some(Replacement::Varint(new_last_ms)),
                5 => Some(Replacement::Varint(new_count)),
                _ => None,
            })
            .ok()
            .map(Replacement::Bytes)
        }),
        _ => None,
    })?;

    Ok(file.trailer.rebuild(file.bytes(), |id| match id {
        ID_METADATA => Some(metadata.clone()),
        ID_IMU => Some(new_imu.clone()),
        ID_EXPOSURE_0 | ID_EXPOSURE_1 => trim_exposures(id),
        _ => None,
    }))
}

/// Camera-style name (`VID_<date>_<time>_<lens>_<seq>.insv`) with the clock
/// moved to the cut's start, so Insta360 Studio treats it like a recording.
/// Falls back to `<stem>_<frame>.insv`. Never collides with an existing file.
fn output_name(file: &Insv, start: usize, out_dir: &Path) -> String {
    let stem = file.path.file_stem().and_then(|s| s.to_str()).unwrap_or("clip");
    // Prefer the camera's own name (kept in the metadata) if the file was renamed.
    let camera_stem = file.meta.original_path.as_deref().and_then(|p| Path::new(p).file_stem()?.to_str());
    let is_camera_style = |stem: &str| {
        let parts: Vec<&str> = stem.split('_').collect();
        parts.len() == 5
            && parts[0] == "VID"
            && parts[1].len() == 8
            && parts[2].len() == 6
            && parts[1..3].iter().all(|p| p.bytes().all(|b| b.is_ascii_digit()))
    };
    let camera_style = is_camera_style(stem) || camera_stem.is_some_and(is_camera_style);
    let parts: Vec<&str> = if is_camera_style(stem) { stem } else { camera_stem.unwrap_or(stem) }.split('_').collect();
    let first_us = file.meta.first_frame_us.unwrap_or(0);
    let exposures = file.exposures(0).unwrap_or_default();
    let preroll = exposures.iter().take_while(|e| e.t_us < first_us).count();
    let shift_s = exposures.get(preroll + start).map_or(0, |e| (e.t_us as i64 - first_us as i64).div_euclid(1_000_000));

    for bump in 0.. {
        let stamp = camera_style.then(|| {
            let stamp: u64 = format!("{}{}", parts[1], parts[2]).parse().unwrap_or(0);
            format!("{:014}", shift_datetime(stamp, shift_s + bump))
        });
        let name = if let Some(s) = stamp.filter(|s| s.len() == 14) {
            format!("VID_{}_{}_{}_{}.insv", &s[..8], &s[8..], parts[3], parts[4])
        } else if bump == 0 {
            format!("{stem}_{start}.insv")
        } else {
            format!("{stem}_{start}_{bump}.insv")
        };
        if !out_dir.join(&name).exists() {
            return name;
        }
    }
    unreachable!()
}

/// Adds seconds to a `YYYYMMDDhhmmss` number.
fn shift_datetime(stamp: u64, seconds: i64) -> u64 {
    let (date, time) = (stamp / 1_000_000, stamp % 1_000_000);
    let (y, m, d) = ((date / 10000) as i64, (date / 100 % 100) as i64, (date % 100) as i64);
    let secs = days_from_civil(y, m, d) * 86400 + (time / 10000) as i64 * 3600 + (time / 100 % 100) as i64 * 60 + (time % 100) as i64 + seconds;
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    let (y, m, d) = civil_from_days(days);
    ((y * 10000 + m * 100 + d) * 1_000_000 + rem / 3600 * 10000 + rem / 60 % 60 * 100 + rem % 60) as u64
}

// Howard Hinnant's civil calendar algorithms.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::shift_datetime;

    #[test]
    fn datetime_shift_crosses_boundaries() {
        assert_eq!(shift_datetime(20260708163546, 10), 20260708163556);
        assert_eq!(shift_datetime(20261231235959, 1), 20270101000000);
        assert_eq!(shift_datetime(20240228235930, 45), 20240229000015);
        assert_eq!(shift_datetime(20260301000005, -10), 20260228235955);
    }
}
