//! Streaming MP4 writer for exports: one video track (H.264/HEVC from an
//! encoder) plus an optional audio track whose sample description is copied
//! from the source. Samples stream into `mdat`; `moov` is written at the end.

use std::{
    fs::File,
    io::{BufWriter, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use crate::{
    Result,
    mp4w::{SampleTable, boxed, full_box},
};

const MOVIE_TIMESCALE: u32 = 1000;
const IDENTITY_MATRIX: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];
const LANGUAGE_UND: u16 = 0x55c4;

pub struct VideoSpec {
    /// Sample entry type, e.g. `avc1` / `hvc1`.
    pub sample_entry: [u8; 4],
    /// Configuration box type, e.g. `avcC` / `hvcC`.
    pub config_box: [u8; 4],
    pub width: u32,
    pub height: u32,
    pub timescale: u32,
}

pub struct AudioSpec {
    /// Payload of the `stsd` box (version/flags, count, entries).
    pub stsd: Vec<u8>,
    pub timescale: u32,
    /// Encoder delay at the start of the track, skipped with an edit list.
    pub priming: u32,
    /// Audible length after the priming (0: everything written).
    pub length: u64,
}

pub struct Muxer {
    /// `None` once finished.
    out: Option<BufWriter<File>>,
    path: PathBuf,
    tmp: PathBuf,
    mdat_start: u64,
    position: u64,
    video_spec: VideoSpec,
    video: SampleTable,
    audio: Option<(AudioSpec, SampleTable)>,
}

impl Muxer {
    pub fn create(path: &Path, video_spec: VideoSpec, audio: Option<AudioSpec>) -> Result<Self> {
        let (tmp, file) = crate::create_partial(path)?;
        let mut out = BufWriter::with_capacity(4 << 20, file);
        let mut ftyp = b"isom".to_vec();
        ftyp.extend_from_slice(&0x200u32.to_be_bytes());
        for brand in [b"isom", b"iso2", &video_spec.sample_entry, b"mp41"] {
            ftyp.extend_from_slice(brand);
        }
        let ftyp = boxed(b"ftyp", &ftyp);
        out.write_all(&ftyp)?;
        // 64-bit mdat header; the size is patched in `finish`.
        let mdat_start = ftyp.len() as u64;
        out.write_all(&1u32.to_be_bytes())?;
        out.write_all(b"mdat")?;
        out.write_all(&0u64.to_be_bytes())?;
        Ok(Self {
            out: Some(out),
            path: path.to_path_buf(),
            tmp,
            mdat_start,
            position: mdat_start + 16,
            video_spec,
            video: SampleTable { sync: Some(Vec::new()), ..Default::default() },
            audio: audio.map(|a| (a, SampleTable::default())),
        })
    }

    pub fn write_video(&mut self, data: &[u8], duration: u32, keyframe: bool) -> Result<()> {
        if keyframe {
            self.video.sync.get_or_insert_default().push(self.video.sizes.len() as u32 + 1);
        }
        push(self.out.as_mut().unwrap(), &mut self.position, &mut self.video, data, duration)
    }

    pub fn write_audio(&mut self, data: &[u8], duration: u32) -> Result<()> {
        let Some((_, table)) = &mut self.audio else { return Ok(()) };
        push(self.out.as_mut().unwrap(), &mut self.position, table, data, duration)
    }

    /// Writes `moov` (with the encoder's avcC/hvcC payload) and finalises the file.
    pub fn finish(mut self, video_config: &[u8]) -> Result<u64> {
        let (path, tmp) = (self.path.clone(), self.tmp.clone());
        let mdat_size = self.position - self.mdat_start;
        let movie_duration = |d: u64, ts: u32| d * MOVIE_TIMESCALE as u64 / ts.max(1) as u64;
        let v = &self.video_spec;
        let video_movie = movie_duration(self.video.duration(), v.timescale);
        let mut duration = video_movie;
        let mut traks = trak(
            1,
            video_movie,
            (v.width, v.height),
            Media {
                mdhd: mdhd(v.timescale, self.video.duration()),
                hdlr: hdlr(b"vide", "VideoHandler"),
                header: full_box(b"vmhd", 0, 1, &[0; 8]),
                stsd: visual_stsd(v, video_config),
                table: &self.video,
            },
            None,
        );
        if let Some((spec, table)) = &self.audio {
            let mut audible = table.duration().saturating_sub(spec.priming as u64);
            if spec.length > 0 {
                audible = audible.min(spec.length);
            }
            let audio_movie = movie_duration(audible, spec.timescale);
            duration = duration.max(audio_movie);
            traks.extend(trak(
                2,
                audio_movie,
                (0, 0),
                Media {
                    mdhd: mdhd(spec.timescale, table.duration()),
                    hdlr: hdlr(b"soun", "SoundHandler"),
                    header: full_box(b"smhd", 0, 0, &[0; 4]),
                    stsd: boxed(b"stsd", &spec.stsd),
                    table,
                },
                (spec.priming > 0).then_some(spec.priming as u64),
            ));
        }
        let mut moov = mvhd(duration, if self.audio.is_some() { 3 } else { 2 });
        moov.extend(traks);
        let mut out = self.out.take().unwrap();
        out.write_all(&boxed(b"moov", &moov))?;

        let mut file = out.into_inner().map_err(|e| e.into_error())?;
        file.seek(SeekFrom::Start(self.mdat_start + 8))?;
        file.write_all(&mdat_size.to_be_bytes())?;
        file.sync_all()?;
        std::fs::rename(&tmp, &path)?;
        Ok(std::fs::metadata(&path)?.len())
    }
}

impl Drop for Muxer {
    /// An unfinished export (error or cancel) leaves no partial file behind.
    fn drop(&mut self) {
        if self.out.take().is_some() {
            let _ = std::fs::remove_file(&self.tmp);
        }
    }
}

fn push(out: &mut BufWriter<File>, position: &mut u64, table: &mut SampleTable, data: &[u8], duration: u32) -> Result<()> {
    out.write_all(data)?;
    table.offsets.push(*position);
    table.sizes.push(data.len() as u32);
    table.durations.push(duration);
    *position += data.len() as u64;
    Ok(())
}

fn be(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_be_bytes()).collect()
}

fn mvhd(duration: u64, next_track: u32) -> Vec<u8> {
    let mut b = be(&[0, 0, MOVIE_TIMESCALE, duration as u32, 0x0001_0000]);
    b.extend_from_slice(&0x0100u16.to_be_bytes());
    b.extend_from_slice(&[0; 10]);
    b.extend(be(&IDENTITY_MATRIX));
    b.extend_from_slice(&[0; 24]);
    b.extend(be(&[next_track]));
    full_box(b"mvhd", 0, 0, &b)
}

fn mdhd(timescale: u32, duration: u64) -> Vec<u8> {
    let mut b = be(&[0, 0, timescale, duration as u32]);
    b.extend_from_slice(&LANGUAGE_UND.to_be_bytes());
    b.extend_from_slice(&[0; 2]);
    full_box(b"mdhd", 0, 0, &b)
}

fn hdlr(handler: &[u8; 4], name: &str) -> Vec<u8> {
    let mut b = be(&[0]);
    b.extend_from_slice(handler);
    b.extend_from_slice(&[0; 12]);
    b.extend_from_slice(name.as_bytes());
    b.push(0);
    full_box(b"hdlr", 0, 0, &b)
}

/// A track's media boxes and samples.
struct Media<'a> {
    mdhd: Vec<u8>,
    hdlr: Vec<u8>,
    /// `vmhd` or `smhd`.
    header: Vec<u8>,
    stsd: Vec<u8>,
    table: &'a SampleTable,
}

/// A `trak` box; `skip` media ticks at the start are hidden with an edit list.
fn trak(id: u32, movie_duration: u64, (width, height): (u32, u32), media: Media<'_>, skip: Option<u64>) -> Vec<u8> {
    let is_audio = width == 0;
    let mut tkhd = be(&[0, 0, id, 0, movie_duration as u32, 0, 0]);
    tkhd.extend_from_slice(&[0; 4]); // layer, alternate group
    tkhd.extend_from_slice(&(if is_audio { 0x0100u16 } else { 0 }).to_be_bytes());
    tkhd.extend_from_slice(&[0; 2]);
    tkhd.extend(be(&IDENTITY_MATRIX));
    tkhd.extend(be(&[width << 16, height << 16]));
    let tkhd = full_box(b"tkhd", 0, 3, &tkhd);

    let dref = full_box(b"dref", 0, 0, &[be(&[1]), full_box(b"url ", 0, 1, &[])].concat());
    let mut stbl = media.stsd;
    stbl.extend(media.table.boxes());
    let minf = [media.header, boxed(b"dinf", &dref), boxed(b"stbl", &stbl)].concat();
    let mdia = [media.mdhd, media.hdlr, boxed(b"minf", &minf)].concat();
    let edts = skip.map_or(Vec::new(), |skip| {
        let mut elst = be(&[1, movie_duration as u32, skip as u32]);
        elst.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // rate 1.0
        boxed(b"edts", &full_box(b"elst", 0, 0, &elst))
    });
    boxed(b"trak", &[tkhd, edts, boxed(b"mdia", &mdia)].concat())
}

fn visual_stsd(v: &VideoSpec, config: &[u8]) -> Vec<u8> {
    let mut entry = vec![0u8; 6];
    entry.extend_from_slice(&1u16.to_be_bytes()); // data reference index
    entry.extend_from_slice(&[0; 16]);
    entry.extend_from_slice(&(v.width as u16).to_be_bytes());
    entry.extend_from_slice(&(v.height as u16).to_be_bytes());
    entry.extend(be(&[0x0048_0000, 0x0048_0000, 0]));
    entry.extend_from_slice(&1u16.to_be_bytes()); // frame count
    entry.extend_from_slice(&[0; 32]); // compressor name
    entry.extend_from_slice(&0x0018u16.to_be_bytes());
    entry.extend_from_slice(&(-1i16).to_be_bytes());
    entry.extend(boxed(&v.config_box, config));
    // BT.709, limited range.
    let mut colr = b"nclx".to_vec();
    colr.extend_from_slice(&[0, 1, 0, 1, 0, 1, 0]);
    entry.extend(boxed(b"colr", &colr));
    full_box(b"stsd", 0, 0, &[be(&[1]), boxed(&v.sample_entry, &entry)].concat())
}
