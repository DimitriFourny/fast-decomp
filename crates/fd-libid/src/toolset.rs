//! Which toolset made a program, from what the image still says, and which signature files
//! apply to it (docs/internals/LIBID.md, section 5).

use fd_image::{Format, Image};

use crate::file::Meta;

/// What an image says about the toolset that linked it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Toolset {
    /// The family: `msvc` for a PE that Microsoft's linker (or one that writes its version,
    /// lld-link) made, else `gnu`.
    pub family: &'static str,
    /// The builds of the tools that made the objects, from the Rich header (`33030`), sorted.
    pub builds: Vec<u32>,
    /// The linker version of the PE optional header (`14.38`).
    pub linker: Option<(u8, u8)>,
}

impl Toolset {
    /// `MSVC 14.38 (Rich: 33030 33135)`, for messages.
    pub fn describe(&self) -> String {
        let mut s = self.family.to_string();
        if let Some((major, minor)) = self.linker {
            s.push_str(&format!(" linker {major}.{minor}"));
        }
        if !self.builds.is_empty() {
            let b: Vec<String> = self.builds.iter().map(u32::to_string).collect();
            s.push_str(&format!(", Rich builds {}", b.join(" ")));
        }
        s
    }
}

/// Reads the toolset facts of an image.
pub fn identify(image: &Image) -> Toolset {
    if image.format() != Format::Pe {
        return Toolset { family: "gnu", ..Toolset::default() };
    }
    let data = image.data();
    let rd32 = |at: usize| data.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let pe = rd32(0x3c).map_or(0, |v| v as usize);
    let linker = data.get(pe + 26..pe + 28).map(|b| (b[0], b[1]));
    let builds = rich_builds(data, pe);
    let msvc = !builds.is_empty() || linker.is_some_and(|(major, _)| major >= 14);
    Toolset { family: if msvc { "msvc" } else { "gnu" }, builds, linker }
}

/// The tool builds of the Rich header between the DOS stub and the PE header: `DanS` ^ key,
/// then (product << 16 | build, count) pairs ^ key, then `Rich`, key.
fn rich_builds(data: &[u8], pe: usize) -> Vec<u32> {
    let end = pe.min(data.len());
    let Some(stub) = data.get(..end) else { return Vec::new() };
    let Some(rich) = stub.windows(4).rposition(|w| w == b"Rich") else { return Vec::new() };
    let Some(key) = stub.get(rich + 4..rich + 8).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])) else {
        return Vec::new();
    };
    let word = |at: usize| stub.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) ^ key);
    let mut builds = Vec::new();
    let mut at = rich;
    while at >= 8 {
        at -= 8;
        let (Some(id), Some(_count)) = (word(at), word(at + 4)) else { break };
        if id == u32::from_le_bytes(*b"DanS") {
            break;
        }
        if id != 0 && (id >> 16) != 0 {
            builds.push(id & 0xffff);
        }
    }
    builds.sort_unstable();
    builds.dedup();
    builds
}

/// Which files are used for a program, and by which rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selection {
    /// These files (indices), together: their library builds are in the Rich header.
    Builds(Vec<usize>),
    /// These files: their toolset is the linker's version.
    Version(Vec<usize>),
    /// The toolset could not be read: each of these files is tried alone, and the one that
    /// names the most functions is used.
    Best(Vec<usize>),
    /// No file of the program's family.
    None,
}

impl Selection {
    pub fn files(&self) -> &[usize] {
        match self {
            Selection::Builds(f) | Selection::Version(f) | Selection::Best(f) => f,
            Selection::None => &[],
        }
    }

    pub fn rule(&self) -> &'static str {
        match self {
            Selection::Builds(_) => "the Rich header names the build of their library objects",
            Selection::Version(_) => "their toolset is the linker version",
            Selection::Best(_) => "toolset unknown: the file that names the most functions",
            Selection::None => "no signature file for this kind of program",
        }
    }
}

/// The files that apply to a program of `toolset`: those whose library builds the Rich header
/// lists; else those of the linker's toolset version; else, for a program of their family whose
/// toolset cannot be read or has no file, every file of the family (one at a time).
pub fn select(files: &[&Meta], toolset: &Toolset) -> Selection {
    let family: Vec<usize> = (0..files.len()).filter(|&i| files[i].family == toolset.family).collect();
    if family.is_empty() {
        return Selection::None;
    }
    let by_build: Vec<usize> = family
        .iter()
        .copied()
        .filter(|&i| {
            files[i].builds.iter().any(|b| {
                b.rsplit('.').next().and_then(|n| n.parse::<u32>().ok()).is_some_and(|n| toolset.builds.contains(&n))
            })
        })
        .collect();
    if !by_build.is_empty() {
        return Selection::Builds(by_build);
    }
    if let Some((major, minor)) = toolset.linker {
        let version = format!("{major}.{minor}");
        let by_version: Vec<usize> =
            family.iter().copied().filter(|&i| files[i].toolsets.contains(&version)).collect();
        if !by_version.is_empty() {
            return Selection::Version(by_version);
        }
    }
    Selection::Best(family)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(family: &str, toolsets: &[&str], builds: &[&str]) -> Meta {
        Meta {
            family: family.to_string(),
            toolsets: toolsets.iter().map(|s| s.to_string()).collect(),
            builds: builds.iter().map(|s| s.to_string()).collect(),
            origin: Vec::new(),
        }
    }

    #[test]
    fn selection() {
        let a = meta("msvc", &["14.38"], &["19.38.33030"]);
        let b = meta("msvc", &["14.44"], &["19.44.35207"]);
        let c = meta("gnu", &[], &[]);
        let files = [&a, &b, &c];
        let t = |builds: &[u32], linker| Toolset { family: "msvc", builds: builds.to_vec(), linker };
        assert_eq!(select(&files, &t(&[33030, 33135], Some((14, 38)))), Selection::Builds(vec![0]));
        assert_eq!(select(&files, &t(&[], Some((14, 44)))), Selection::Version(vec![1]));
        assert_eq!(select(&files, &t(&[30136], Some((14, 29)))), Selection::Best(vec![0, 1]));
        let gnu = Toolset { family: "gnu", ..Toolset::default() };
        assert_eq!(select(&files, &gnu), Selection::Best(vec![2]));
        assert_eq!(select(&[&a], &gnu), Selection::None);
    }

    #[test]
    fn rich_header() {
        // A DOS stub with a Rich header of two tools, key 0x11223344.
        let key = 0x1122_3344u32;
        let mut stub = vec![0u8; 0x80];
        for w in [u32::from_le_bytes(*b"DanS"), 0, 0, 0, (0x0104 << 16) | 33030, 5, (0x0105 << 16) | 33135, 9] {
            stub.extend_from_slice(&(w ^ key).to_le_bytes());
        }
        stub.extend_from_slice(b"Rich");
        stub.extend_from_slice(&key.to_le_bytes());
        let pe = stub.len();
        assert_eq!(rich_builds(&stub, pe), vec![33030, 33135]);
        for cut in 0..stub.len() {
            let _ = rich_builds(&stub[..cut], pe);
        }
    }
}
