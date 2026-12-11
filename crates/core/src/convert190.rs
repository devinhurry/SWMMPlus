//! Make a separate Switch mod folder using 1.9.0 game files as a read-only reference.

use std::{
    collections::VecDeque,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};

use uk_content::prelude::Endian;
use uk_mod::{
    pack::ModPacker,
    unpack::{ModReader, ModUnpacker},
};

use crate::{rebase, savage_wind::GameFiles};

const BASE: &str = "01007EF00011E000";
const DLC: &str = "01007EF00011F001";
const RSTB: &str = "System/Resource/ResourceSizeTable.product.srsizetable";

/// Convert a Switch romfs mod. Neither the source nor the game reference is modified.
pub fn convert(source: &Path, reference: &Path, output_parent: &Path) -> Result<PathBuf> {
    ensure!(output_parent.is_dir(), "The output folder does not exist");
    if source.is_dir() {
        let input = fs::canonicalize(source)?;
        let output = fs::canonicalize(output_parent)?;
        ensure!(
            !output.starts_with(&input),
            "Choose an output folder outside the source mod"
        );
    }
    let stem = if source.is_dir() {
        source.file_name()
    } else {
        source.file_stem()
    }
    .context("The source mod needs a name")?;
    let mut name = stem.to_os_string();
    name.push("-1.9.0");
    let destination = output_parent.join(name);
    ensure!(
        !destination.exists(),
        "The output already exists: {}",
        destination.display()
    );

    let temp = tempfile::Builder::new()
        .prefix(".swmm-convert-")
        .tempdir_in(output_parent)?;
    let unpacked;
    let source_dir = if source.is_dir() {
        source
    } else if source.is_file() {
        let ext = source
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        unpacked =
            crate::import::extract_archive_into(source, &ext, &temp.path().join("unpacked"))?;
        &unpacked
    } else {
        bail!("The source mod does not exist");
    };
    let mod_root = find_mod_root(source_dir)?;
    ensure!(
        !mod_root.join("options").exists(),
        "Mods with selectable options are not supported by this converter"
    );
    for title in [BASE, DLC] {
        ensure!(
            !mod_root.join(title).join("exefs").exists(),
            "Mods with ExeFS patches are not supported by this converter"
        );
    }

    let needed = required_game_files(&mod_root.join(BASE).join("romfs"))?;
    let reference_dir = if reference.is_dir() {
        find_game_root(reference)?
    } else {
        let target = temp.path().join("reference");
        let mut image = RomfsImage::open(reference)?;
        image.extract_all(&target)?;
        target
    };
    for name in &needed {
        ensure!(
            reference_dir.join(name).is_file(),
            "The game reference is missing {name}"
        );
    }
    let version = fs::read_to_string(reference_dir.join("System/Version.txt"))?;
    ensure!(
        version.trim_matches(|c: char| c.is_whitespace() || c == '\0') == "1.9.0",
        "The selected game data is not version 1.9.0 (found {})",
        version.trim()
    );

    let stage = temp.path().join("mod");
    for title in [BASE, DLC] {
        let romfs = mod_root.join(title).join("romfs");
        if romfs.is_dir() {
            copy_romfs(&romfs, &stage.join(title).join("romfs"), Path::new(""))?;
        }
    }
    rebase::rebase_tree_silent(&stage, &[reference_dir.clone()])
        .context("Could not adapt the mod's game data")?;

    // Use the same pack, slim, merge and RSTB writer as normal SWMM+ installation.
    // Never publish the staging copy as a successful conversion.
    let rebuilt = temp.path().join("rebuilt");
    let pool = rayon::ThreadPoolBuilder::new().num_threads(2).build()?;
    pool.install(|| rebuild(&stage, &reference_dir, reference, temp.path(), &rebuilt))?;

    // create_dir reserves the name without replacing an existing folder, including in a race.
    fs::create_dir(&destination)
        .with_context(|| format!("Could not create {}", destination.display()))?;
    let publish = (|| -> Result<()> {
        for title in [BASE, DLC] {
            let path = rebuilt.join(title);
            if path.exists() {
                fs::rename(path, destination.join(title))?;
            }
        }
        Ok(())
    })();
    if let Err(error) = publish {
        let _ = fs::remove_dir_all(&destination);
        return Err(error);
    }
    Ok(destination)
}

fn rebuild(
    stage: &Path,
    reference: &Path,
    original_reference: &Path,
    work: &Path,
    output: &Path,
) -> Result<()> {
    let all_aoc = find_dlc_references(original_reference, work)?;
    let aoc = all_aoc
        .iter()
        .rev()
        .find(|dir| dir.join("Pack/AocMainField.pack").is_file())
        .cloned();
    ensure!(
        !stage.join(DLC).is_dir() || aoc.is_some(),
        "This mod includes DLC files. The original SWMM+ converter also needs the original DLC reference (aoc1/romfs, or aoc/*.img alongside the game data)"
    );
    let game = GameFiles {
        romfs: reference.to_path_buf(),
        aoc,
        all_aoc,
        version: Some("1.9.0".into()),
        aoc_version: None,
    };
    let dump = crate::savage_wind::build_dump(&game)
        .context("Could not open the 1.9.0 game reference for SWMM+'s converter")?;
    let package = ModPacker::new(
        stage,
        work.join("package"),
        Some(crate::import::auto_meta(stage, stage)),
        vec![dump.clone()],
    )?
    .pack()
    .context("The original SWMM+ packaging step failed; no converted folder was created")?;
    if let Err(error) = crate::slim::slim_mod(&package, &dump) {
        log::warn!("Could not remove unchanged game resources from the package: {error:?}");
    }
    let reader = ModReader::open(&package, vec![])?;
    let language = reader
        .manifest
        .languages()
        .into_iter()
        .next()
        .unwrap_or_default();
    let updates = ModUnpacker::new(
        dump.clone(),
        Endian::Little,
        language,
        vec![reader],
        output.to_path_buf(),
    )
    .without_version_files()
    .unpack()
    .context("The original SWMM+ merge/export step failed")?;
    let restored = crate::stock::restore_merged(
        &output.join(BASE).join("romfs"),
        &output.join(DLC).join("romfs"),
        &game,
        None,
    );
    // Keep the original post-merge size corrections before calling the shared RSTB writer.
    for (file, dlc, size, game_size) in restored.rewritten {
        let name = crate::savage_wind::rstb_name(file.strip_prefix("Aoc/0010/").unwrap_or(&file));
        let canon = if dlc {
            format!("Aoc/0010/{name}")
        } else {
            name
        };
        if let Some(estimate) =
            rstb::calc::calc_from_size_and_name(size, &canon, rstb::Endian::Little)
        {
            let key: smartstring::alias::String = canon.as_str().into();
            updates
                .entry(key.clone())
                .and_modify(|v| *v = (*v).max(Some(estimate)))
                .or_insert(Some(estimate));
            uk_mod::unpack::RSTB_SIZE_HINTS
                .entry(key)
                .and_modify(|v| v.0 = v.0.max(size.min(u32::MAX as usize) as u32))
                .or_insert((
                    size.min(u32::MAX as usize) as u32,
                    game_size.min(u32::MAX as usize) as u32,
                ));
        }
    }
    crate::deploy::write_rstb(
        output,
        crate::settings::Platform::Switch,
        updates,
        &dump,
        Some(reference),
    )
}

fn find_dlc_references(reference: &Path, work: &Path) -> Result<Vec<PathBuf>> {
    let start = if reference.is_dir() {
        reference
    } else {
        reference.parent().context("Invalid reference path")?
    };
    let mut roots = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for parent in start.ancestors().take(3) {
        for n in 1..=crate::savage_wind::AOC_MAX {
            let dir = parent.join(format!("aoc{n}"));
            for dir in [dir.join("romfs"), dir] {
                if dir.join("System/AocVersion.txt").is_file() && seen.insert(dir.clone()) {
                    roots.push(dir);
                }
            }
        }
        let images = parent.join("aoc");
        if images.is_dir() {
            let mut entries = fs::read_dir(images)?.collect::<std::io::Result<Vec<_>>>()?;
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                let path = entry.path();
                if path.extension().and_then(|x| x.to_str()) == Some("img")
                    && seen.insert(path.clone())
                {
                    let to = work.join(format!("dlc-reference-{}", roots.len()));
                    RomfsImage::open(&path)?.extract_all(&to)?;
                    ensure!(
                        to.join("System/AocVersion.txt").is_file(),
                        "The DLC image has no AocVersion.txt"
                    );
                    roots.push(to);
                }
            }
        }
        if !roots.is_empty() {
            break;
        }
    }
    Ok(roots)
}

fn find_mod_root(root: &Path) -> Result<PathBuf> {
    let mut queue = VecDeque::from([(root.to_path_buf(), 0usize)]);
    while let Some((dir, depth)) = queue.pop_front() {
        if dir.join(BASE).join("romfs").is_dir() {
            return Ok(dir);
        }
        if depth >= 8 {
            continue;
        }
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                queue.push_back((entry.path(), depth + 1));
            }
        }
    }
    bail!("No Switch mod found: expected {BASE}/romfs in the selected folder or archive")
}

fn copy_romfs(from: &Path, to: &Path, relative: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == ".DS_Store" {
            continue;
        }
        let rel = relative.join(&name);
        if rel == Path::new("System/Version.txt") {
            continue;
        }
        let kind = entry.file_type()?;
        ensure!(
            !kind.is_symlink(),
            "The mod contains a symbolic link: {}",
            entry.path().display()
        );
        if kind.is_dir() {
            copy_romfs(&entry.path(), &to.join(name), &rel)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), to.join(name))?;
        } else {
            bail!("Unsupported file in mod: {}", entry.path().display());
        }
    }
    Ok(())
}

fn required_game_files(base: &Path) -> Result<Vec<String>> {
    let mut files = vec!["System/Version.txt".to_string()];
    for file in ["Actor/ActorInfo.product.sbyml", "Pack/Bootup.pack", RSTB] {
        if base.join(file).is_file() {
            files.push(file.to_string());
        }
    }
    if base.join("Pack").is_dir() {
        for entry in fs::read_dir(base.join("Pack"))? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type()?.is_file() && crate::texts::language(&name).is_some() {
                files.push(format!("Pack/{name}"));
            }
        }
    }
    Ok(files)
}

fn find_game_root(path: &Path) -> Result<PathBuf> {
    for root in [
        path.to_path_buf(),
        path.join("romfs"),
        path.join("extracted/romfs"),
    ] {
        if root.join("System/Version.txt").is_file() {
            return Ok(root);
        }
    }
    bail!("Could not find System/Version.txt in the selected game folder")
}

struct RomfsImage {
    file: File,
    index: Vec<u8>,
    count: usize,
    data_end: u64,
}

impl RomfsImage {
    fn open(path: &Path) -> Result<Self> {
        let mut file = File::open(path).context("Could not open the game image")?;
        let len = file.metadata()?.len();
        let mut header = [0u8; 32];
        file.read_exact(&mut header)
            .context("Invalid game image header")?;
        ensure!(
            &header[..8] == b"DMROMFS1",
            "Unsupported game image format; select an extracted romfs folder or a DMROMFS1 image"
        );
        let n = |i| -> Result<u64> { Ok(u64::from_le_bytes(header[i..i + 8].try_into()?)) };
        let (offset, size, count) = (n(8)?, n(16)?, n(24)?);
        ensure!(
            offset >= 32 && offset.checked_add(size).is_some_and(|end| end <= len),
            "The game image index is incomplete"
        );
        ensure!(
            count > 0 && count.checked_mul(24).is_some_and(|bytes| bytes <= size),
            "Invalid game image index"
        );
        ensure!(
            size <= 64 * 1024 * 1024,
            "The game image index is too large"
        );
        let mut index = vec![0; size as usize];
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(&mut index)?;
        Ok(Self {
            file,
            index,
            count: count as usize,
            data_end: offset,
        })
    }

    fn entry(&self, n: usize) -> Result<(u64, u64, &[u8], u8, u8)> {
        ensure!(n < self.count, "Invalid game image entry");
        let off = n * 24;
        let d = &self.index[off..off + 24];
        let a = u64::from_le_bytes(d[0..8].try_into()?);
        let b = u64::from_le_bytes(d[8..16].try_into()?);
        let start = self.count * 24 + u32::from_le_bytes(d[16..20].try_into()?) as usize;
        let len = u16::from_le_bytes(d[20..22].try_into()?) as usize;
        let name = self
            .index
            .get(start..start.saturating_add(len))
            .context("Invalid game image file name")?;
        Ok((a, b, name, d[22], d[23]))
    }

    fn extract(&mut self, path: &str, dest: &Path) -> Result<()> {
        let mut index = 0;
        for component in path.split('/') {
            let (first, count, _, kind, _) = self.entry(index)?;
            ensure!(
                kind == 0
                    && first
                        .checked_add(count)
                        .is_some_and(|end| end <= self.count as u64),
                "Invalid game image directory"
            );
            let mut found = None;
            for i in first..first + count {
                if self.entry(i as usize)?.2 == component.as_bytes() {
                    found = Some(i as usize);
                    break;
                }
            }
            index = found.with_context(|| format!("The game image is missing {path}"))?;
        }
        let (offset, size, _, kind, flags) = self.entry(index)?;
        ensure!(
            kind == 1
                && flags == 0
                && offset >= 32
                && offset
                    .checked_add(size)
                    .is_some_and(|end| end <= self.data_end),
            "Invalid or damaged game image file: {path}"
        );
        fs::create_dir_all(dest.parent().context("Invalid destination")?)?;
        self.file.seek(SeekFrom::Start(offset))?;
        let copied = io::copy(&mut (&mut self.file).take(size), &mut File::create(dest)?)?;
        ensure!(copied == size, "Incomplete game image file: {path}");
        Ok(())
    }

    fn extract_all(&mut self, destination: &Path) -> Result<()> {
        let mut queue = VecDeque::from([(0usize, PathBuf::new())]);
        while let Some((index, relative)) = queue.pop_front() {
            let (first, count, _, kind, _) = self.entry(index)?;
            ensure!(
                kind == 0
                    && first
                        .checked_add(count)
                        .is_some_and(|end| end <= self.count as u64),
                "Invalid game image directory"
            );
            fs::create_dir_all(destination.join(&relative))?;
            for child in first..first + count {
                ensure!(child as usize > index, "Invalid game image directory cycle");
                let (_, _, name, kind, _) = self.entry(child as usize)?;
                let name = std::str::from_utf8(name)?;
                ensure!(
                    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\']),
                    "Invalid game image path"
                );
                let path = relative.join(name);
                if kind == 0 {
                    queue.push_back((child as usize, path));
                } else {
                    self.extract(
                        path.to_str().context("Invalid game image path")?,
                        &destination.join(&path),
                    )?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn write(path: &Path, bytes: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn aamp_long_string_parameters_are_preserved() {
        use roead::aamp::{Parameter, ParameterIO, ParameterObject};
        let text = "long mod parameter ".repeat(100);
        let source = ParameterIO::new().with_object(
            "General",
            ParameterObject::new().with_parameter("Value", Parameter::StringRef(text.into())),
        );
        let parsed = ParameterIO::from_binary(source.to_binary()).unwrap();
        assert_eq!(parsed, source);
    }

    #[test]
    fn conversion_creates_a_separate_folder_without_old_version_or_cheats() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("mod");
        let game = temp.path().join("game");
        let output = temp.path().join("output");
        fs::create_dir(&output).unwrap();
        write(
            &source.join(BASE).join("romfs/System/Version.txt"),
            b"1.6.0",
        );
        write(
            &source.join(BASE).join("romfs/Actor/custom.bin"),
            b"mod data",
        );
        write(&source.join(BASE).join("cheats/old.txt"), b"old cheats");
        write(&source.join(DLC).join("romfs/Pack/AocMainField.pack"), b"");
        write(&game.join("System/Version.txt"), b"1.9.0\n");
        write(
            &game.join("Map/MainField/A-1/A-1.00_Clustering.sblwp"),
            b"test reference",
        );
        write(&temp.path().join("aoc1/System/AocVersion.txt"), b"3.0");
        write(
            &temp.path().join("aoc1/Pack/AocMainField.pack"),
            &roead::sarc::SarcWriter::new(roead::Endian::Little)
                .with_file("test.bin", b"reference DLC resource".to_vec())
                .to_binary(),
        );

        let result = convert(&source, &game, &output).unwrap();
        assert_eq!(
            fs::read(result.join(BASE).join("romfs/Actor/custom.bin")).unwrap(),
            b"mod data"
        );
        assert!(!result.join(BASE).join("romfs/System/Version.txt").exists());
        assert!(!result.join(BASE).join("cheats").exists());
        assert!(
            result
                .join(DLC)
                .join("romfs/Pack/AocMainField.pack")
                .metadata()
                .unwrap()
                .len()
                > 0
        );
        assert_eq!(
            fs::read(source.join(BASE).join("romfs/System/Version.txt")).unwrap(),
            b"1.6.0"
        );
        assert_eq!(
            fs::read(game.join("System/Version.txt")).unwrap(),
            b"1.9.0\n"
        );
        assert!(convert(&source, &game, &output).is_err());
        assert_eq!(
            fs::read(result.join(BASE).join("romfs/Actor/custom.bin")).unwrap(),
            b"mod data"
        );
    }

    #[test]
    fn wrong_game_version_does_not_leave_a_result() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("mod");
        let game = temp.path().join("game");
        write(&source.join(BASE).join("romfs/file"), b"a");
        write(&game.join("System/Version.txt"), b"1.6.0");
        assert!(convert(&source, &game, temp.path()).is_err());
        assert!(!temp.path().join("mod-1.9.0").exists());
    }

    #[test]
    fn accepts_a_7z_mod_with_chinese_names() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        let archive = temp.path().join("林可儿.7z");
        let game = temp.path().join("game");
        write(
            &source.join(BASE).join("romfs/Actor/custom.bin"),
            b"mod data",
        );
        write(&game.join("System/Version.txt"), b"1.9.0");
        write(
            &game.join("Map/MainField/A-1/A-1.00_Clustering.sblwp"),
            b"test reference",
        );
        sevenz_rust::compress_to_path(&source, &archive).unwrap();
        let result = convert(&archive, &game, temp.path()).unwrap();
        assert_eq!(
            fs::read(result.join(BASE).join("romfs/Actor/custom.bin")).unwrap(),
            b"mod data"
        );
        assert!(archive.is_file());
    }

    fn image(path: &Path, flags: u8) {
        // Root -> System -> Version.txt; the name offsets refer to the pool after the three entries.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"DMROMFS1");
        bytes.extend_from_slice(&37u64.to_le_bytes());
        bytes.extend_from_slice(&89u64.to_le_bytes());
        bytes.extend_from_slice(&3u64.to_le_bytes());
        bytes.extend_from_slice(b"1.9.0");
        let mut entry = |a: u64, b: u64, name: u32, len: u16, kind: u8, flags: u8| {
            bytes.extend_from_slice(&a.to_le_bytes());
            bytes.extend_from_slice(&b.to_le_bytes());
            bytes.extend_from_slice(&name.to_le_bytes());
            bytes.extend_from_slice(&len.to_le_bytes());
            bytes.extend_from_slice(&[kind, flags]);
        };
        entry(1, 1, 0, 0, 0, 0);
        entry(2, 1, 0, 6, 0, 0);
        entry(32, 5, 6, 11, 1, flags);
        bytes.extend_from_slice(b"SystemVersion.txt");
        write(path, &bytes);
    }

    #[test]
    fn game_image_reads_only_requested_valid_files() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("game.img");
        image(&path, 0);
        let mut game = RomfsImage::open(&path).unwrap();
        let version = temp.path().join("reference/System/Version.txt");
        game.extract("System/Version.txt", &version).unwrap();
        assert_eq!(fs::read(version).unwrap(), b"1.9.0");
        assert!(
            game.extract("System/missing", &temp.path().join("missing"))
                .is_err()
        );
        image(&path, 1);
        assert!(
            RomfsImage::open(&path)
                .unwrap()
                .extract("System/Version.txt", &temp.path().join("bad"))
                .is_err()
        );
    }

    #[test]
    #[ignore = "requires SWMM_TEST_MOD and SWMM_TEST_GAME paths"]
    fn actual_mod_and_image() {
        let source = PathBuf::from(std::env::var_os("SWMM_TEST_MOD").unwrap());
        let game = PathBuf::from(std::env::var_os("SWMM_TEST_GAME").unwrap());
        let out = tempfile::tempdir().unwrap();
        let result = convert(&source, &game, out.path()).unwrap();
        for file in [
            "01007EF00011E000/romfs/Actor/ActorInfo.product.sbyml",
            "01007EF00011E000/romfs/Pack/Bootup.pack",
            "01007EF00011E000/romfs/Pack/Bootup_CNzh.pack",
        ] {
            assert_ne!(
                fs::read(source.join(file)).unwrap(),
                fs::read(result.join(file)).unwrap()
            );
        }
        assert!(!result.join("01007EF00011E000/cheats").exists());
        assert!(
            !result
                .join("01007EF00011E000/romfs/System/Version.txt")
                .exists()
        );
        let reference_pack = out.path().join("reference-Bootup.pack");
        RomfsImage::open(&game)
            .unwrap()
            .extract("Pack/Bootup.pack", &reference_pack)
            .unwrap();
        let game_pack = fs::read(reference_pack).unwrap();
        let output_pack = fs::read(result.join(BASE).join("romfs/Pack/Bootup.pack")).unwrap();
        let game_pack = roead::sarc::Sarc::new(&game_pack).unwrap();
        let output_pack = roead::sarc::Sarc::new(&output_pack).unwrap();
        for file in ["SLink2/SLink2DB.sbslnk", "ELink2/ELink2DB.sbelnk"] {
            assert_eq!(
                output_pack.get_data(file).unwrap(),
                game_pack.get_data(file).unwrap(),
                "A stale 1.6 stock resource must be rebuilt from the 1.9 reference: {file}"
            );
        }
    }
}
