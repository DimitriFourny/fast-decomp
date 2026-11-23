//! Substring search over many short texts (function names, strings) for the session: the texts
//! concatenated once, searched with `str::find` (no per-query lower-casing or allocation per
//! text). A session builds them on first use: the strings once, the names again after a change
//! of the project.

/// Texts `0..n`, text `k` at `text[starts[k]..starts[k + 1] - 1]` (each ends with a NUL, which
/// no needle without one can match across).
pub(crate) struct Blob {
    text: String,
    starts: Vec<u32>,
}

impl Blob {
    /// Builds from `n` texts; `fill(k, out)` appends text `k`.
    pub(crate) fn build(n: usize, mut fill: impl FnMut(usize, &mut String)) -> Blob {
        let mut text = String::new();
        let mut starts = Vec::with_capacity(n + 1);
        let mut item = String::new();
        for k in 0..n {
            starts.push(text.len() as u32);
            item.clear();
            fill(k, &mut item);
            // A NUL inside a text would join it to the next one.
            if item.contains('\0') {
                item = item.replace('\0', " ");
            }
            text.push_str(&item);
            text.push('\0');
        }
        starts.push(text.len() as u32);
        Blob { text, starts }
    }

    pub(crate) fn len(&self) -> usize {
        self.starts.len().saturating_sub(1)
    }

    /// Text `k`.
    pub(crate) fn get(&self, k: usize) -> &str {
        let (Some(&a), Some(&b)) = (self.starts.get(k), self.starts.get(k + 1)) else { return "" };
        self.text.get(a as usize..(b as usize).saturating_sub(1)).unwrap_or("")
    }

    /// The texts containing `needle`, ascending (each once).
    pub(crate) fn containing(&self, needle: &str) -> Vec<usize> {
        let mut out: Vec<usize> = Vec::new();
        if needle.is_empty() {
            return (0..self.len()).collect();
        }
        let mut from = 0;
        while let Some(at) = self.text[from..].find(needle) {
            let pos = (from + at) as u32;
            let k = self.starts.partition_point(|&s| s <= pos) - 1;
            if out.last() != Some(&k) {
                out.push(k);
            }
            // The next match starts in the next text.
            from = self.starts.get(k + 1).map_or(self.text.len(), |&s| s as usize);
            if from >= self.text.len() {
                break;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_each_text_once_and_never_across_two() {
        let words = ["alpha", "beta", "alphabet", "gamma", "ab"];
        let blob = Blob::build(words.len(), |k, out| out.push_str(words[k]));
        assert_eq!(blob.containing("alpha"), vec![0, 2]);
        assert_eq!(blob.containing("a"), vec![0, 1, 2, 3, 4]);
        assert_eq!(blob.containing("ab"), vec![2, 4]);
        assert_eq!(blob.containing("abeta"), Vec::<usize>::new());
        assert_eq!(blob.containing("ag"), Vec::<usize>::new());
        assert_eq!(blob.get(3), "gamma");
        assert_eq!(blob.len(), 5);
    }
}
