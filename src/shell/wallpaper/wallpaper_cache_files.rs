// Original WallpaperCache native disk format and actual Toolkit decoder.
use super::wallpaper_revision::PictureKey;
use lawn_toolkit::{
    base::{
        geometry::{Rect, Size},
        hash::{Algorithm, CryptographicHash},
        paths,
        thread_pool::ThreadPool,
        uuid::Uuid,
    },
    ui::bitmap::{Bitmap, Format, Scaling},
};
use std::{
    fs::{self, DirBuilder, File, FileTimes, OpenOptions},
    io::{self, Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    time::SystemTime,
};
const MAGIC: [u8; 4] = *b"CFWP";
pub const CACHE_VERSION: u32 = 2;
pub const MAX_CACHED_FILES: usize = 4;
const MAX_DECODE_SIDE: i32 = 16384;
pub fn default_directory() -> PathBuf {
    paths::cache_home().join("cutefish/wallpapers")
}
pub fn cache_key(path: &Path, device_size: Size) -> Vec<u8> {
    PictureKey::observe(path, device_size).map_or_else(Vec::new, |key| key.disk_key(CACHE_VERSION))
}
fn cache_file_path(directory: &Path, key: &[u8]) -> PathBuf {
    directory.join(CryptographicHash::hash_hex(key, Algorithm::Sha1))
}
pub fn decode(path: &Path, device_size: Size) -> Bitmap<'static> {
    if path.as_os_str().is_empty()
        || device_size.is_empty()
        || device_size.width > MAX_DECODE_SIDE
        || device_size.height > MAX_DECODE_SIDE
    {
        return Bitmap::default();
    }
    let mut image = Bitmap::decode_file(path, device_size, Scaling::Cover, true);
    if image.is_null() {
        return image;
    }
    let cover = Size::new(
        image.width().max(device_size.width),
        image.height().max(device_size.height),
    );
    if image.size() != cover {
        image = image.scaled(cover.width, cover.height, true);
    }
    if image.size() != device_size {
        image = image.copy(Rect::new(
            (cover.width - device_size.width) / 2,
            (cover.height - device_size.height) / 2,
            device_size.width,
            device_size.height,
        ));
    }
    if image.format() != Format::Argb32Premultiplied {
        image = image.converted(Format::Argb32Premultiplied);
    }
    image
}
fn read_u32(file: &mut File) -> io::Result<u32> {
    let mut bytes = [0u8; 4];
    file.read_exact(&mut bytes)?;
    Ok(u32::from_ne_bytes(bytes))
}
fn read_payload(file: &mut File, key: &[u8]) -> io::Result<Option<Bitmap<'static>>> {
    let info = file.metadata()?;
    if !info.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic)?;
    let key_len = read_u32(file)?;
    if magic != MAGIC || key_len >= 65536 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut stored = vec![0u8; key_len as usize];
    file.read_exact(&mut stored)?;
    // Hash collision is not corruption; never delete another key's file.
    if stored != key {
        return Ok(None);
    }
    let width = read_u32(file)? as i32;
    let height = read_u32(file)? as i32;
    let stride = read_u32(file)?;
    if width <= 0
        || height <= 0
        || width > MAX_DECODE_SIDE
        || height > MAX_DECODE_SIDE
        || stride != width as u32 * 4
        || 8 + u64::from(key_len) + 12 + u64::from(stride) * height as u64 != info.len()
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bitmap = Bitmap::new(width, height, Format::Argb32Premultiplied);
    if bitmap.is_null() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    for y in 0..height {
        let row = bitmap.scan_line_mut(y).ok_or(io::ErrorKind::InvalidData)?;
        file.read_exact(
            row.get_mut(..stride as usize)
                .ok_or(io::ErrorKind::InvalidData)?,
        )?;
    }
    Ok(Some(bitmap))
}
fn read_cache_file(path: &Path, key: &[u8]) -> Bitmap<'static> {
    // Cache entries are regular files; avoid blocking on alien FIFO/symlink entries.
    let Ok(mut file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
    else {
        return Bitmap::default();
    };
    let inode = file.metadata().ok().map(|info| (info.dev(), info.ino()));
    match read_payload(&mut file, key) {
        Ok(Some(bitmap)) => {
            let now = SystemTime::now();
            let _ = file.set_times(FileTimes::new().set_accessed(now).set_modified(now));
            bitmap
        }
        Ok(None) => Bitmap::default(),
        Err(_) => {
            drop(file);
            // Corrupt cache entries are removed only if the opened inode
            // is still the named regular file; a concurrent replacement is
            // not the corrupt entry we examined.
            if inode.is_some()
                && fs::symlink_metadata(path)
                    .ok()
                    .filter(|info| info.is_file())
                    .map(|info| (info.dev(), info.ino()))
                    == inode
            {
                let _ = fs::remove_file(path);
            }
            Bitmap::default()
        }
    }
}
fn trim_directory(directory: &Path) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut entries: Vec<_> = entries
        .flatten()
        .filter_map(|entry| {
            if entry.file_name().as_bytes().first() == Some(&b'.') {
                return None;
            }
            let path = entry.path();
            let info = fs::metadata(&path).ok()?;
            info.is_file()
                .then_some((info.mtime(), info.mtime_nsec(), path))
        })
        .collect();
    entries.sort_by(|a, b| b.cmp(a));
    for (_, _, path) in entries.into_iter().skip(MAX_CACHED_FILES) {
        let _ = fs::remove_file(path);
    }
}
fn write_payload(file: &mut File, key: &[u8], bitmap: &Bitmap<'_>) -> io::Result<()> {
    let len = u32::try_from(key.len()).map_err(|_| io::ErrorKind::InvalidData)?;
    if len >= 65536
        || bitmap.is_null()
        || bitmap.width() > MAX_DECODE_SIDE
        || bitmap.height() > MAX_DECODE_SIDE
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let stride = bitmap.width() as u32 * 4;
    file.write_all(&MAGIC)?;
    file.write_all(&len.to_ne_bytes())?;
    file.write_all(key)?;
    file.write_all(&bitmap.width().to_ne_bytes())?;
    file.write_all(&bitmap.height().to_ne_bytes())?;
    file.write_all(&stride.to_ne_bytes())?;
    for y in 0..bitmap.height() {
        let row = bitmap.scan_line(y).ok_or(io::ErrorKind::InvalidData)?;
        file.write_all(
            row.get(..stride as usize)
                .ok_or(io::ErrorKind::InvalidData)?,
        )?;
    }
    file.flush()
}
fn write_cache_file(directory: &Path, path: &Path, key: &[u8], bitmap: &Bitmap<'_>) {
    if bitmap.format() != Format::Argb32Premultiplied
        || DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory)
            .is_err()
    {
        return;
    }
    let Some(name) = path.file_name() else {
        return;
    };
    let mut temporary = name.to_os_string();
    temporary.push(format!(".{}", Uuid::generate()));
    let temporary = directory.join(temporary);
    let Ok(mut file) = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
    else {
        return;
    };
    let ok = write_payload(&mut file, key, bitmap).is_ok();
    drop(file);
    if !ok || fs::rename(&temporary, path).is_err() {
        let _ = fs::remove_file(temporary);
        return;
    }
    trim_directory(directory);
}
pub fn cached_or_decode(path: &Path, device_size: Size, directory: &Path) -> Bitmap<'static> {
    let Some(key) = PictureKey::observe(path, device_size) else {
        return Bitmap::default();
    };
    let image = cached_or_decode_key(&key, directory);
    if key.matches_selection(path, device_size) {
        image
    } else {
        Bitmap::default()
    }
}
/// The disk and in-flight request use the identical captured key. Validate
/// the source before and after loading, and only schedule writes for bytes
/// obtained while that revision was observed.
pub(super) fn cached_or_decode_key(key: &PictureKey, directory: &Path) -> Bitmap<'static> {
    let encoded = key.disk_key(CACHE_VERSION);
    let filename = cache_file_path(directory, &encoded);
    let Some((image, write)) = key.read_current(|path, size| {
        if !directory.as_os_str().is_empty() {
            let cached = read_cache_file(&filename, &encoded);
            if !cached.is_null() {
                return (cached, false);
            }
        }
        (decode(path, size), !directory.as_os_str().is_empty())
    }) else {
        return Bitmap::default();
    };
    if write && !image.is_null() {
        let directory = directory.to_path_buf();
        let image = image.clone();
        ThreadPool::global()
            .post(move || write_cache_file(&directory, &filename, &encoded, &image));
    }
    image
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::fs::FileExt,
        thread,
        time::{Duration, Instant},
    };
    struct TestDir(PathBuf);
    impl TestDir {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("lawn-wallpaper-cache-{}", Uuid::generate()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn picture(width: i32, height: i32, argb: u32) -> Bitmap<'static> {
        let mut bitmap = Bitmap::new(width, height, Format::Argb32Premultiplied);
        bitmap.fill(argb);
        bitmap
    }
    #[test]
    fn source_wallpaper_decode_center_cover_and_actual_png() {
        let dir = TestDir::new();
        let path = dir.path("thirds.png");
        let mut image = picture(300, 100, 0xff000000);
        for y in 0..100 {
            for x in 0..300 {
                image.set_pixel(
                    x,
                    y,
                    if x < 100 {
                        0xffff0000
                    } else if x < 200 {
                        0xff00ff00
                    } else {
                        0xff0000ff
                    },
                );
            }
        }
        assert!(image.save_png(&path));
        let square = decode(&path, Size::new(60, 60));
        assert_eq!(square.size(), Size::new(60, 60));
        assert_eq!(square.pixel(1, 1), 0xff00ff00);
        assert_eq!(square.pixel(58, 58), 0xff00ff00);
        let wide = decode(&path, Size::new(150, 50));
        assert_eq!(wide.size(), Size::new(150, 50));
        assert_eq!(wide.format(), Format::Argb32Premultiplied);
        assert_eq!(wide.pixel(2, 25), 0xffff0000);
        assert_eq!(wide.pixel(147, 25), 0xff0000ff);
        assert!(decode(&dir.path("missing.png"), Size::new(60, 60)).is_null());
        assert!(decode(&path, Size::new(16385, 1)).is_null());
    }
    #[test]
    fn source_wallpaper_native_disk_cache_async_edit_collision_corruption_and_trim() {
        let dir = TestDir::new();
        let cache = dir.path("cache");
        let path = dir.path("grey.png");
        let size = Size::new(32, 24);
        assert!(picture(64, 48, 0xff808080).save_png(&path));
        let key = cache_key(&path, size);
        assert!(!key.is_empty());
        let file = cache_file_path(&cache, &key);
        assert_eq!(
            cached_or_decode(&path, size, &cache).pixel(31, 23),
            0xff808080
        );
        let end = Instant::now() + Duration::from_secs(5);
        while !file.is_file() {
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(5));
        }
        let data = fs::read(&file).unwrap();
        assert_eq!(&data[..4], b"CFWP");
        assert_eq!(
            u32::from_ne_bytes(data[4..8].try_into().unwrap()) as usize,
            key.len()
        );
        assert_eq!(&data[8..8 + key.len()], &key);
        let marker = 0xff123456u32;
        let f = OpenOptions::new().write(true).open(&file).unwrap();
        f.write_all_at(&marker.to_ne_bytes(), data.len() as u64 - 4)
            .unwrap();
        drop(f);
        assert_eq!(cached_or_decode(&path, size, &cache).pixel(31, 23), marker);
        assert!(read_cache_file(&file, b"different key").is_null());
        assert!(file.is_file());
        let old_modified = path.metadata().unwrap().modified().unwrap();
        assert!(picture(64, 48, 0xff202020).save_png(&path));
        File::open(&path)
            .unwrap()
            .set_times(FileTimes::new().set_modified(old_modified + Duration::from_secs(2)))
            .unwrap();
        let edited_key = cache_key(&path, size);
        assert_ne!(key, edited_key);
        assert_eq!(
            cached_or_decode(&path, size, &cache).pixel(31, 23),
            0xff202020
        );
        let edited = cache_file_path(&cache, &edited_key);
        let end = Instant::now() + Duration::from_secs(5);
        while !edited.is_file() {
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(5));
        }
        OpenOptions::new()
            .write(true)
            .open(&file)
            .unwrap()
            .set_len(9)
            .unwrap();
        assert!(read_cache_file(&file, &key).is_null());
        assert!(!file.exists());
        let trim = dir.path("trim");
        for i in 0..6 {
            let key = format!("key-{i}").into_bytes();
            let filename = cache_file_path(&trim, &key);
            write_cache_file(&trim, &filename, &key, &picture(4, 3, 0xff334455));
            thread::sleep(Duration::from_millis(3));
        }
        assert_eq!(fs::read_dir(&trim).unwrap().count(), MAX_CACHED_FILES);
        assert!(cache_file_path(&trim, b"key-5").is_file());
    }
}
