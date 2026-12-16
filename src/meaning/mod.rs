//! Meaning recall: find "the video about borrow checking" when the title says
//! "Understanding ownership in Rust".
//!
//! A static embedding model (model2vec format: a token embedding matrix in
//! safetensors plus a BERT tokenizer) turns a title into a vector by
//! averaging the vectors of its tokens. Inference is a table lookup and a
//! mean, so it runs in-crate with no runtime, no network and no tokenizer
//! crate. The model is a separate download the user starts; this program
//! never fetches it. `omacortex meaning install <dir>` checks each file
//! against the SHA-256 sums below, which are compiled in, before copying it.
//!
//! Vectors live in the activity database (`meaning_vectors`), keyed by row
//! id, and are deleted with their row. Recall fuses the keyword list with
//! the meaning list by reciprocal rank fusion; with no model installed it
//! never runs and keyword output is unchanged.

mod safetensors;
mod tokenizer;
#[rustfmt::skip]
mod unicode;

use crate::store::{Item, Store};
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
pub use tokenizer::WordPiece;

/// The model on Hugging Face, pinned to one revision.
pub const REPO: &str = "minishlab/potion-base-8M";
pub const REVISION: &str = "bf8b056651a2c21b8d2565580b8569da283cab23";
/// Stored with the vectors, so vectors from another model are never mixed in.
pub const MODEL_ID: &str = "potion-base-8M@bf8b056";

pub struct ModelFile<'a> {
    pub name: &'a str,
    pub sha256: &'a str,
    pub bytes: u64,
}

pub const FILES: [ModelFile<'static>; 2] = [
    ModelFile {
        name: "model.safetensors",
        sha256: "f65d0f325faadc1e121c319e2faa41170d3fa07d8c89abd48ca5358d9a223de2",
        bytes: 30_236_760,
    },
    ModelFile {
        name: "tokenizer.json",
        sha256: "e67e803f624fb4d67dea1c730d06e1067e1b14d830e2c2202569e3ef0f70bb50",
        bytes: 683_666,
    },
];

/// Where `install.sh --meaning` and the README download a file from.
pub fn url(file: &ModelFile) -> String {
    format!(
        "https://huggingface.co/{REPO}/resolve/{REVISION}/{}",
        file.name
    )
}

/// Reciprocal rank fusion constant.
pub const RRF_K: f64 = 60.0;
/// Cosine similarity below which a meaning match is not shown. Tuned on the
/// labelled fixture in `tests::tune_floor_with_the_real_model`: on
/// potion-base-8M none of its 40 unrelated questions reaches it (the highest
/// scores 0.392) and 13 of its 28 wanted titles do. Precision over recall:
/// a loose match labelled "meaning" is still noise in an agent's context.
pub const FLOOR: f32 = 0.40;
/// The longest a text gets, in tokens, as in model2vec.
const MAX_TOKENS: usize = 512;
/// Label on recall items that only meaning found.
pub const MATCH_MEANING: &str = "meaning";

pub struct Model {
    tok: WordPiece,
    dim: usize,
    rows: usize,
    emb: Vec<f32>,
}

impl Model {
    /// Load an installed model from `dir`.
    pub fn load(dir: &Path) -> Result<Self, String> {
        let read = |name: &str| {
            std::fs::read(dir.join(name)).map_err(|e| format!("{}: {e}", dir.join(name).display()))
        };
        let tok = WordPiece::from_json(&read("tokenizer.json")?)?;
        let m = safetensors::read(&read("model.safetensors")?, "embeddings")?;
        Self::new(tok, m.rows, m.cols, m.data)
    }

    pub fn new(tok: WordPiece, rows: usize, dim: usize, emb: Vec<f32>) -> Result<Self, String> {
        if dim == 0 || emb.len() != rows * dim {
            return Err("model: the embedding matrix is empty or misshapen".into());
        }
        Ok(Self {
            tok,
            dim,
            rows,
            emb,
        })
    }

    #[cfg(test)]
    pub fn dim(&self) -> usize {
        self.dim
    }

    /// The unit vector for `text`: the mean of the vectors of its known
    /// tokens, scaled to length one. All zeros when no token is known.
    pub fn embed(&self, text: &str) -> Vec<f32> {
        let mut sum = vec![0f32; self.dim];
        let mut n = 0usize;
        let unk = self.tok.unk();
        for id in self.tok.encode(text) {
            let id = id as usize;
            if id == unk as usize || id >= self.rows {
                continue;
            }
            let row = &self.emb[id * self.dim..(id + 1) * self.dim];
            sum.iter_mut().zip(row).for_each(|(s, r)| *s += r);
            n += 1;
            if n == MAX_TOKENS {
                break;
            }
        }
        let norm = sum.iter().map(|v| v * v).sum::<f32>().sqrt();
        if n > 0 && norm > 0.0 {
            sum.iter_mut().for_each(|v| *v /= norm);
        }
        sum
    }
}

/// A unit vector as stored: its scale as a little-endian f32, then one
/// signed byte per dimension. A quarter of the f32 size; cosine scores move
/// by well under 0.01.
pub fn quantize(v: &[f32]) -> Vec<u8> {
    let max = v.iter().fold(0f32, |m, x| m.max(x.abs()));
    let scale = if max > 0.0 { max / 127.0 } else { 0.0 };
    let mut out = scale.to_le_bytes().to_vec();
    out.extend(v.iter().map(|x| {
        let q = if scale > 0.0 {
            (x / scale).round()
        } else {
            0.0
        };
        q.clamp(-127.0, 127.0) as i8 as u8
    }));
    out
}

/// Cosine similarity of a unit query vector and a stored vector, without
/// quantizing the query: the reference `Probe` is checked against. A vector
/// of another length (another model) scores zero.
#[cfg(test)]
pub fn score(q: &[f32], stored: &[u8]) -> f32 {
    if stored.len() != q.len() + 4 {
        return 0.0;
    }
    let scale = f32::from_le_bytes([stored[0], stored[1], stored[2], stored[3]]);
    let dot: f32 = q
        .iter()
        .zip(&stored[4..])
        .map(|(a, &b)| a * f32::from(b as i8))
        .sum();
    dot * scale
}

/// A query vector prepared for scoring many stored vectors: quantized the
/// same way, so each score is an integer dot product the compiler can
/// vectorize. Adds at most about 0.01 of error to a cosine.
pub struct Probe {
    q: Vec<i8>,
    scale: f32,
}

impl Probe {
    pub fn new(query: &[f32]) -> Self {
        let stored = quantize(query);
        Self {
            scale: f32::from_le_bytes([stored[0], stored[1], stored[2], stored[3]]),
            q: stored[4..].iter().map(|b| *b as i8).collect(),
        }
    }

    pub fn score(&self, stored: &[u8]) -> f32 {
        if stored.len() != self.q.len() + 4 {
            return 0.0;
        }
        let scale = f32::from_le_bytes([stored[0], stored[1], stored[2], stored[3]]);
        let dot: i32 = self
            .q
            .iter()
            .zip(&stored[4..])
            .map(|(a, b)| i32::from(*a) * i32::from(*b as i8))
            .sum();
        dot as f32 * scale * self.scale
    }
}

fn key(i: &Item) -> (&str, &str, &str) {
    (&i.kind, &i.app, &i.title)
}

/// Reciprocal rank fusion of the keyword list and the meaning list, each
/// best first. Keyword items keep their fields; items only meaning found
/// are labelled. Ties keep keyword order first, so with an empty meaning
/// list the keyword list comes back unchanged.
pub fn fuse(keyword: Vec<Item>, meaning: Vec<Item>, limit: usize) -> Vec<Item> {
    let rrf = |rank: usize| 1.0 / (RRF_K + rank as f64 + 1.0);
    let mut fused: Vec<(f64, Item)> = keyword
        .into_iter()
        .enumerate()
        .map(|(r, i)| (rrf(r), i))
        .collect();
    let at: HashMap<(String, String, String), usize> = fused
        .iter()
        .enumerate()
        .map(|(n, (_, i))| {
            let (k, a, t) = key(i);
            ((k.to_string(), a.to_string(), t.to_string()), n)
        })
        .collect();
    for (r, mut item) in meaning.into_iter().enumerate() {
        let (k, a, t) = key(&item);
        match at.get(&(k.to_string(), a.to_string(), t.to_string())) {
            Some(&n) => fused[n].0 += rrf(r),
            None => {
                item.matched = Some(MATCH_MEANING);
                fused.push((rrf(r), item));
            }
        }
    }
    // Stable: equal scores keep keyword items ahead.
    fused.sort_by(|a, b| b.0.total_cmp(&a.0));
    fused.into_iter().take(limit).map(|(_, i)| i).collect()
}

/// Embed library rows that have no vector yet, `batch` at a time, until
/// none are left or `stop` returns true. The store is locked only to read a
/// batch and to write its vectors, never while embedding, so the recorder
/// is not held up. Returns how many vectors were stored.
pub fn index_pending(
    store: &Store,
    model: &Model,
    model_id: &str,
    batch: usize,
    pause: std::time::Duration,
    stop: &dyn Fn() -> bool,
) -> usize {
    let mut total = 0;
    while !stop() {
        let rows = match store.unembedded(batch) {
            Ok(rows) if !rows.is_empty() => rows,
            _ => break,
        };
        let embedded: Vec<_> = rows
            .into_iter()
            .map(|r| {
                let v = quantize(&model.embed(&r.text));
                (r, v)
            })
            .collect();
        match store.put_vectors(model_id, &embedded) {
            // The model was removed, or every row changed under us: stop
            // rather than spin; the next pass picks up what is left.
            Ok(0) | Err(_) => break,
            Ok(n) => total += n,
        }
        std::thread::sleep(pause);
    }
    total
}

/// Whether every model file is present in `dir`.
pub fn installed(dir: &Path) -> bool {
    FILES.iter().all(|f| dir.join(f.name).is_file())
}

/// Check each of `files` in `from` against its size and SHA-256, then copy
/// them into `to` (0700) as 0600 files. Nothing is copied unless every
/// file checks out.
pub fn install_files(from: &Path, to: &Path, files: &[ModelFile]) -> Result<(), String> {
    for f in files {
        let path = from.join(f.name);
        let len = std::fs::metadata(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?
            .len();
        if len != f.bytes {
            return Err(format!(
                "{}: {len} bytes, expected {} (wrong file or revision?)",
                path.display(),
                f.bytes
            ));
        }
        let sum = crate::sha256::file_hex(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        if sum != f.sha256 {
            return Err(format!(
                "{}: sha256 {sum} does not match the pinned {}",
                path.display(),
                f.sha256
            ));
        }
    }
    std::fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
    std::fs::set_permissions(to, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("{}: {e}", to.display()))?;
    for f in files {
        let part = to.join(format!("{}.part", f.name));
        let _ = std::fs::remove_file(&part);
        let copy = || -> std::io::Result<()> {
            let mut src = std::fs::File::open(from.join(f.name))?;
            let mut dst = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&part)?;
            std::io::copy(&mut src, &mut dst)?;
            dst.sync_all()?;
            std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o600))?;
            std::fs::rename(&part, to.join(f.name))
        };
        copy().map_err(|e| {
            let _ = std::fs::remove_file(&part);
            format!("{}: {e}", to.join(f.name).display())
        })?;
    }
    Ok(())
}

/// Delete the model directory. Returns whether there was one.
pub fn remove_files(dir: &Path) -> std::io::Result<bool> {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A tiny model: a handful of words in 4 dimensions. "borrow" and
    /// "checking" point the way "ownership" and "rust" do; bread words point
    /// elsewhere; "zebra" is nearly orthogonal to everything.
    pub fn synthetic() -> Model {
        let words: [(&str, [f32; 4]); 12] = [
            ("[PAD]", [0.0, 0.0, 0.0, 0.0]),
            ("[UNK]", [9.0, 9.0, 9.0, 9.0]),
            ("rust", [1.0, 0.1, 0.0, 0.0]),
            ("ownership", [0.9, 0.2, 0.0, 0.1]),
            ("borrow", [0.95, 0.15, 0.0, 0.0]),
            ("checking", [0.8, 0.3, 0.1, 0.0]),
            ("understanding", [0.3, 0.3, 0.3, 0.3]),
            ("in", [0.1, 0.1, 0.1, 0.1]),
            ("bread", [0.0, 0.0, 1.0, 0.1]),
            ("baking", [0.0, 0.1, 0.9, 0.0]),
            ("sourdough", [0.0, 0.0, 0.95, 0.2]),
            ("zebra", [0.0, 0.1, 0.0, -1.0]),
        ];
        let vocab = words
            .iter()
            .enumerate()
            .map(|(i, (w, _))| ((*w).to_string(), i as u32))
            .collect();
        let emb = words.iter().flat_map(|(_, v)| *v).collect();
        Model::new(WordPiece::new(vocab, "[UNK]").unwrap(), words.len(), 4, emb).unwrap()
    }

    /// The same model written to `dir` as tokenizer.json and safetensors.
    pub fn write_synthetic(dir: &Path) {
        let m = synthetic();
        let mut words: Vec<(&String, &u32)> = m.tok.vocab().iter().collect();
        words.sort_by_key(|(_, id)| **id);
        let vocab: serde_json::Map<String, serde_json::Value> = words
            .iter()
            .map(|(w, id)| ((*w).clone(), serde_json::json!(id)))
            .collect();
        let tok = serde_json::json!({
            "normalizer": {"type": "BertNormalizer", "clean_text": true, "handle_chinese_chars": true,
                           "strip_accents": null, "lowercase": true},
            "pre_tokenizer": {"type": "BertPreTokenizer"},
            "model": {"type": "WordPiece", "unk_token": "[UNK]", "vocab": vocab},
        });
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("tokenizer.json"), tok.to_string()).unwrap();
        let data: Vec<u8> = m.emb.iter().flat_map(|v| v.to_le_bytes()).collect();
        std::fs::write(
            dir.join("model.safetensors"),
            safetensors::write("embeddings", "F32", m.rows, m.dim, &data),
        )
        .unwrap();
    }

    fn cos(m: &Model, a: &str, b: &str) -> f32 {
        score(&m.embed(a), &quantize(&m.embed(b)))
    }

    #[test]
    fn embeds_mean_pooled_unit_vectors_without_unknown_tokens() {
        let m = synthetic();
        let v = m.embed("Rust");
        let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-6);
        // The unknown token's huge vector is ignored, not averaged in.
        assert_eq!(m.embed("rust qqq"), m.embed("rust"));
        assert_eq!(m.embed("qqq"), vec![0.0; 4]);
        assert_eq!(m.embed(""), vec![0.0; 4]);
        assert!(cos(&m, "borrow checking", "Understanding ownership in Rust") > 0.9);
        assert!(cos(&m, "baking", "Sourdough bread") > 0.9);
        assert!(cos(&m, "borrow checking", "Sourdough bread") < 0.3);
        assert!(cos(&m, "zebra", "Sourdough bread") < FLOOR);
        assert_eq!(cos(&m, "qqq", "rust"), 0.0);
    }

    fn item(title: &str) -> Item {
        Item {
            kind: "page".into(),
            title: title.into(),
            app: "example.com".into(),
            site: String::new(),
            creator: String::new(),
            location: String::new(),
            content: String::new(),
            first_seen: 0.0,
            last_seen: 0.0,
            seconds: 0.0,
            times: 1,
            last_id: 1,
            matched: None,
        }
    }

    fn titles(items: &[Item]) -> Vec<(&str, Option<&str>)> {
        items
            .iter()
            .map(|i| (i.title.as_str(), i.matched))
            .collect()
    }

    #[test]
    fn fusion_is_reciprocal_rank_with_keyword_first_on_ties() {
        let words = vec![item("a"), item("b"), item("c")];
        // Nothing from meaning: the keyword list, untouched.
        assert_eq!(fuse(words.clone(), Vec::new(), 10), words);
        // "d" ties with "a" (both first in their list): keyword wins the tie.
        // "b", also found by meaning, rises above "d"; "c" stays last.
        let fused = fuse(words.clone(), vec![item("d"), item("b")], 10);
        assert_eq!(
            titles(&fused),
            [
                ("b", None),
                ("a", None),
                ("d", Some(MATCH_MEANING)),
                ("c", None)
            ]
        );
        // b scores 1/62 + 1/62, more than a's 1/61; a and d tie at 1/61.
        assert_eq!(
            titles(&fuse(words, vec![item("d")], 2)),
            [("a", None), ("d", Some(MATCH_MEANING))]
        );
        // Same title from another app or of another kind is another thing.
        let mut other = item("a");
        other.app = "other.example".into();
        assert_eq!(fuse(vec![item("a")], vec![other], 5).len(), 2);
    }

    #[test]
    fn quantized_scores_stay_close() {
        let m = synthetic();
        for (a, b) in [("rust", "bread"), ("borrow", "ownership"), ("zebra", "in")] {
            let (va, vb) = (m.embed(a), m.embed(b));
            let exact: f32 = va.iter().zip(&vb).map(|(x, y)| x * y).sum();
            assert!((score(&va, &quantize(&vb)) - exact).abs() < 0.01, "{a} {b}");
        }
        assert_eq!(quantize(&[0.0; 3]), vec![0; 7]);
        for (a, b) in [("rust", "bread"), ("borrow", "ownership"), ("zebra", "in")] {
            let (va, vb) = (m.embed(a), quantize(&m.embed(b)));
            assert!((Probe::new(&va).score(&vb) - score(&va, &vb)).abs() < 0.01);
        }
        assert_eq!(
            Probe::new(&[1.0, 0.0]).score(&quantize(&[1.0, 0.0, 0.0])),
            0.0
        );
        assert_eq!(score(&[1.0, 0.0], &quantize(&[1.0, 0.0, 0.0])), 0.0);
    }

    #[test]
    fn loads_a_model_directory() {
        let dir = std::env::temp_dir().join(format!("oc-model-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tok = r###"{"normalizer": {"type": "BertNormalizer", "clean_text": true, "handle_chinese_chars": true, "strip_accents": null, "lowercase": true},
            "pre_tokenizer": {"type": "BertPreTokenizer"},
            "model": {"type": "WordPiece", "unk_token": "[UNK]", "continuing_subword_prefix": "##", "max_input_chars_per_word": 100,
                      "vocab": {"[UNK]": 0, "rust": 1, "##y": 2}}}"###;
        std::fs::write(dir.join("tokenizer.json"), tok).unwrap();
        let data: Vec<u8> = [0.0f32, 0.0, 3.0, 4.0, 0.0, 1.0]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        std::fs::write(
            dir.join("model.safetensors"),
            safetensors::write("embeddings", "F32", 3, 2, &data),
        )
        .unwrap();
        assert!(installed(&dir));
        let m = Model::load(&dir).unwrap();
        assert_eq!(m.dim(), 2);
        // "rusty" is rust + ##y: (3, 4) + (0, 1), normalised.
        let root = 34f32.sqrt();
        assert_eq!(m.embed("Rusty"), [3.0 / root, 5.0 / root]);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!installed(&dir));
        assert!(Model::load(&dir).is_err());
    }

    #[test]
    fn install_checks_every_file_before_copying_any() {
        let base = std::env::temp_dir().join(format!("oc-install-{}", std::process::id()));
        let (from, to) = (base.join("download"), base.join("data/model"));
        std::fs::create_dir_all(&from).unwrap();
        std::fs::write(from.join("a.bin"), b"model bytes").unwrap();
        std::fs::write(from.join("b.json"), b"{}").unwrap();
        let sum = |p: &str| crate::sha256::file_hex(&from.join(p)).unwrap();
        let (sa, sb) = (sum("a.bin"), sum("b.json"));
        let good = [
            ModelFile {
                name: "a.bin",
                sha256: &sa,
                bytes: 11,
            },
            ModelFile {
                name: "b.json",
                sha256: &sb,
                bytes: 2,
            },
        ];
        // A wrong sum on the second file stops the install before the
        // first is copied.
        let tampered = [
            ModelFile {
                name: "a.bin",
                sha256: &sa,
                bytes: 11,
            },
            ModelFile {
                name: "b.json",
                sha256: &sa,
                bytes: 2,
            },
        ];
        let err = install_files(&from, &to, &tampered).unwrap_err();
        assert!(err.contains("does not match"), "{err}");
        assert!(!to.exists());
        let short = [ModelFile {
            name: "a.bin",
            sha256: &sa,
            bytes: 12,
        }];
        assert!(
            install_files(&from, &to, &short)
                .unwrap_err()
                .contains("bytes")
        );
        let missing = [ModelFile {
            name: "c.bin",
            sha256: &sa,
            bytes: 1,
        }];
        assert!(install_files(&from, &to, &missing).is_err());

        install_files(&from, &to, &good).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&to), 0o700);
        assert_eq!(mode(&to.join("a.bin")), 0o600);
        assert_eq!(std::fs::read(to.join("b.json")).unwrap(), b"{}");
        assert!(!to.join("a.bin.part").exists());
        // Installing again replaces the files in place.
        install_files(&from, &to, &good).unwrap();
        assert!(remove_files(&to).unwrap());
        assert!(!remove_files(&to).unwrap());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn download_instructions_pin_the_compiled_sums() {
        let readme = include_str!("../../README.md");
        let script = include_str!("../../install.sh");
        for f in &FILES {
            assert!(readme.contains(&url(f)), "README lacks {}", url(f));
            assert!(
                readme.contains(f.sha256),
                "README lacks the sum of {}",
                f.name
            );
            assert!(
                script.contains(f.sha256),
                "install.sh lacks the sum of {}",
                f.name
            );
            assert!(script.contains(f.name), "install.sh lacks {}", f.name);
        }
        assert!(script.contains(REVISION) && script.contains(REPO));
        assert!(
            url(&FILES[0]).starts_with("https://huggingface.co/minishlab/potion-base-8M/resolve/")
        );
    }

    /// Titles of the kind a library holds, for tuning against the real model.
    const FIXTURE_DOCS: [&str; 40] = [
        "Understanding ownership in Rust",
        "Interest rates explained The Economist",
        "How the Federal Reserve sets monetary policy",
        "Sourdough bread for beginners",
        "Kneading and proofing dough at home",
        "Bohemian Rhapsody Queen",
        "Clair de Lune Debussy",
        "quarterly-budget-2026.ods",
        "Async Rust: futures and executors explained",
        "Python asyncio tutorial",
        "Training for a marathon in 16 weeks",
        "Best running shoes for long distance",
        "Kubernetes networking deep dive",
        "Docker containers from scratch",
        "The history of the Roman empire",
        "Julius Caesar and the fall of the republic",
        "Learn to play guitar chords",
        "Vegan lasagna recipe",
        "Machine learning crash course",
        "Neural networks from first principles",
        "Hyprland window rules configuration",
        "Arch Linux installation guide",
        "Photosynthesis in plants",
        "Climate change and sea level rise",
        "Mortgage refinancing calculator",
        "Stock market crash of 1929",
        "Learn Spanish in 30 days",
        "Tax return deadline reminder",
        "SQLite full-text search with FTS5",
        "Postgres query planner internals",
        "left off at the auth refactor",
        "Meditation for anxiety",
        "Chess openings for beginners",
        "Black holes and the event horizon",
        "World cup final highlights",
        "Electric cars battery range test",
        "Knitting a scarf pattern",
        "Lo-fi beats to study to",
        "Invoice March 2026.pdf",
        "Wedding speech ideas",
    ];

    /// Recall terms (what is left of a question after time and kind words)
    /// and the title each one is after.
    const FIXTURE_HITS: [(&str, usize); 28] = [
        ("borrow checking", 0),
        ("lifetimes and borrowing", 0),
        ("central bank inflation", 2),
        ("mortgage rates", 24),
        ("baking bread", 3),
        ("baking", 3),
        ("queen song", 5),
        ("piano classical", 6),
        ("spreadsheet budget", 7),
        ("concurrency rust", 8),
        ("jogging", 10),
        ("sneakers", 11),
        ("container orchestration", 12),
        ("ancient rome", 14),
        ("deep learning", 19),
        ("linux install", 21),
        ("global warming", 23),
        ("great depression", 25),
        ("database search index", 28),
        ("login code rewrite", 30),
        ("mindfulness", 31),
        ("astronomy", 33),
        ("football", 34),
        ("electric vehicle", 35),
        ("study music", 37),
        ("bill", 38),
        ("pasta dinner", 17),
        ("language learning", 26),
    ];

    /// Terms that nothing in the fixture is about.
    const FIXTURE_JUNK: [&str; 40] = [
        "zebra migration",
        "dentist appointment",
        "car insurance quote",
        "skateboarding tricks",
        "origami crane",
        "volcano eruption",
        "wine tasting",
        "ballet",
        "plumbing leak",
        "birthday present",
        "parking ticket",
        "hiking boots",
        "cat food",
        "bicycle repair",
        "gardening tomatoes",
        "pottery class",
        "dog grooming",
        "surfing lessons",
        "coffee grinder",
        "dental floss",
        "lawn mower",
        "baby stroller",
        "sunscreen",
        "fishing rod",
        "camping tent",
        "jewelry",
        "perfume",
        "furniture assembly",
        "roof repair",
        "airline baggage",
        "hotel booking",
        "horse riding",
        "bird watching",
        "tattoo design",
        "magic tricks",
        "poker strategy",
        "yoga mat",
        "nail polish",
        "ice hockey",
        "snow shovel",
    ];

    /// How the floor was chosen. Needs the real model, so it is ignored by
    /// default; run with the files from `install.sh --meaning`:
    ///
    ///     OMACORTEX_MEANING_MODEL=~/.local/share/omacortex/model \
    ///       cargo test --release -- --ignored tune_floor --nocapture
    #[test]
    #[ignore = "needs the real model in OMACORTEX_MEANING_MODEL"]
    fn tune_floor_with_the_real_model() {
        let dir = std::env::var_os("OMACORTEX_MEANING_MODEL").expect("OMACORTEX_MEANING_MODEL");
        let dir = Path::new(&dir);
        // Check cached files too, before parsing either the weights or vocabulary.
        for file in &FILES {
            let sum = crate::sha256::file_hex(&dir.join(file.name)).unwrap();
            assert_eq!(sum, file.sha256, "unexpected SHA-256 for {}", file.name);
        }
        let m = Model::load(dir).unwrap();
        tokenizer::tests::assert_reference_ids(&m.tok);
        // For checking against model2vec's own output.
        if let Some(out) = std::env::var_os("OMACORTEX_MEANING_DUMP") {
            let v: Vec<Vec<f32>> = FIXTURE_DOCS.iter().map(|d| m.embed(d)).collect();
            std::fs::write(out, serde_json::to_string(&v).unwrap()).unwrap();
        }
        let docs: Vec<Vec<u8>> = FIXTURE_DOCS.iter().map(|d| quantize(&m.embed(d))).collect();
        let scores = |q: &str| -> Vec<f32> {
            let v = m.embed(q);
            docs.iter().map(|d| score(&v, d)).collect()
        };
        let (mut top1, mut top3, mut hit) = (0, 0, Vec::new());
        for (q, want) in FIXTURE_HITS {
            let s = scores(q);
            let rank = s.iter().filter(|x| **x > s[want]).count();
            top1 += usize::from(rank == 0);
            top3 += usize::from(rank < 3);
            hit.push(s[want]);
        }
        let best = |q: &str| {
            let s = scores(q);
            let i = (0..s.len()).max_by(|a, b| s[*a].total_cmp(&s[*b])).unwrap();
            (s[i], FIXTURE_DOCS[i])
        };
        let junk: Vec<f32> = FIXTURE_JUNK.iter().map(|q| best(q).0).collect();
        println!("top-1 {top1}/{n}, top-3 {top3}/{n}", n = FIXTURE_HITS.len());
        for floor in [0.20, 0.25, 0.30, 0.35, 0.40, 0.45] {
            let kept = hit.iter().filter(|s| **s >= floor).count();
            let leaked = junk.iter().filter(|s| **s >= floor).count();
            println!(
                "floor {floor:.2}: {kept}/{} wanted titles kept, {leaked}/{} unrelated questions answered",
                hit.len(),
                junk.len()
            );
        }
        for (q, j) in FIXTURE_JUNK.iter().zip(&junk) {
            println!("unrelated {q:?}: best {j:.3} {:?}", best(q).1);
        }
        for ((q, _), h) in FIXTURE_HITS.iter().zip(&hit) {
            println!("wanted {q:?}: {h:.3}");
        }
        let worst = junk.iter().fold(f32::MIN, |a, b| a.max(*b));
        println!("highest unrelated score {worst:.3}");
        assert!(worst < FLOOR, "an unrelated question clears the floor");
        assert!(hit.iter().filter(|s| **s >= FLOOR).count() >= 13);
    }
}
