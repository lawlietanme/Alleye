use std::time::Instant;

use memchr::memmem;

use crate::index::{fnv1a_bytes, normalize_search_key, FileIndex, SourceId};

#[derive(Debug, Clone, Default)]
pub struct SearchQuery {
    pub terms: Vec<String>,
    pub exclude_terms: Vec<String>,
    pub ext_hashes: Vec<u32>,
    pub path_terms: Vec<String>,
    pub only_nas: bool,
    pub only_pc: bool,
    pub only_dirs: bool,
    pub only_files: bool,
    pub drive_letters: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub entry_idx: u32,
    pub source_id: SourceId,
    pub name: String,
    pub full_path: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime_unix: i64,
}

#[derive(Debug, Clone)]
pub struct SearchResult {
    pub total_matches: usize,
    pub hits: Vec<SearchHit>,
    pub elapsed_us: u64,
}

impl SearchQuery {
    pub fn parse(raw: &str) -> Self {
        let mut q = Self::default();
        for tok in split_tokens(raw) {
            if tok.is_empty() {
                continue;
            }
            if let Some(neg) = tok.strip_prefix('!') {
                if !neg.is_empty() {
                    q.exclude_terms.push(normalize_search_key(neg));
                }
                continue;
            }
            let lower = normalize_search_key(&tok);
            if lower == "nas:" {
                q.only_nas = true;
            } else if lower == "pc:" {
                q.only_pc = true;
            } else if lower == "folder:" || lower == "dir:" {
                q.only_dirs = true;
            } else if lower == "file:" {
                q.only_files = true;
            } else if lower.len() == 2
                && lower.as_bytes()[1] == b':'
                && lower.as_bytes()[0].is_ascii_alphabetic()
            {
                q.drive_letters.push(lower.as_bytes()[0].to_ascii_lowercase());
            } else if let Some(exts) = lower.strip_prefix("ext:") {
                for ext in exts.split(';') {
                    let ext = ext.trim().trim_start_matches('.');
                    if !ext.is_empty() {
                        q.ext_hashes.push(fnv1a_bytes(ext.as_bytes()));
                    }
                }
            } else if let Some(p) = lower.strip_prefix("path:") {
                if !p.is_empty() {
                    q.path_terms.push(p.to_string());
                }
            } else {
                q.terms.push(lower);
            }
        }
        q
    }
}

fn split_tokens(raw: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in raw.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

impl FileIndex {
    pub fn search(&self, query: &SearchQuery, limit: usize) -> SearchResult {
        let start = Instant::now();

        // Precompute per-source mask once so the hot loop does a single array index check.
        let source_allowed: Vec<bool> = self
            .sources
            .iter()
            .map(|src| {
                if query.only_nas && !src.kind.is_nas() {
                    return false;
                }
                if query.only_pc && !src.kind.is_pc() {
                    return false;
                }
                if !query.drive_letters.is_empty() {
                    let b = src.root_path.as_bytes();
                    let matches_root = b.len() >= 2
                        && b[1] == b':'
                        && query.drive_letters.contains(&b[0].to_ascii_lowercase());
                    let matches_alias = src
                        .alias_drive
                        .map(|d| query.drive_letters.contains(&d.to_ascii_lowercase()))
                        .unwrap_or(false);
                    if !matches_root && !matches_alias {
                        return false;
                    }
                }
                true
            })
            .collect();

        let pos_finders: Vec<memmem::Finder<'_>> = query
            .terms
            .iter()
            .map(|t| memmem::Finder::new(t.as_bytes()))
            .collect();
        let neg_finders: Vec<memmem::Finder<'_>> = query
            .exclude_terms
            .iter()
            .map(|t| memmem::Finder::new(t.as_bytes()))
            .collect();
        let path_finders: Vec<memmem::Finder<'_>> = query
            .path_terms
            .iter()
            .map(|t| memmem::Finder::new(t.as_bytes()))
            .collect();

        let need_ext = !query.ext_hashes.is_empty();
        let need_path = !path_finders.is_empty();
        let mut total_matches = 0usize;
        let mut hits = Vec::with_capacity(limit.min(1024));

        for (i, rec) in self.entries.iter().enumerate() {
            if rec.is_deleted() {
                continue;
            }
            let is_dir = rec.is_dir();
            if query.only_dirs && !is_dir {
                continue;
            }
            if query.only_files && is_dir {
                continue;
            }
            if need_ext && !query.ext_hashes.contains(&rec.ext_hash) {
                continue;
            }
            if !source_allowed
                .get(rec.source_id as usize)
                .copied()
                .unwrap_or(false)
            {
                continue;
            }

            let lower_name = self.name_lower_bytes(rec);
            let mut ok = true;
            for finder in &pos_finders {
                if finder.find(lower_name).is_none() {
                    ok = false;
                    break;
                }
            }
            if !ok {
                continue;
            }
            for finder in &neg_finders {
                if finder.find(lower_name).is_some() {
                    ok = false;
                    break;
                }
            }
            if !ok {
                continue;
            }

            if need_path {
                let fp_lower = normalize_search_key(&self.full_path(i as u32));
                let fp_bytes = fp_lower.as_bytes();
                for finder in &path_finders {
                    if finder.find(fp_bytes).is_none() {
                        ok = false;
                        break;
                    }
                }
                if !ok {
                    continue;
                }
            }

            total_matches += 1;
            if hits.len() < limit {
                let idx = i as u32;
                hits.push(SearchHit {
                    entry_idx: idx,
                    source_id: rec.source_id,
                    name: self.name_of(idx).to_string(),
                    full_path: self.full_path(idx),
                    is_dir,
                    size: rec.size,
                    mtime_unix: rec.mtime_unix,
                });
            }
        }

        SearchResult {
            total_matches,
            hits,
            elapsed_us: start.elapsed().as_micros() as u64,
        }
    }
}
