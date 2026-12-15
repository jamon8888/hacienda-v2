//! Legal-corpus passage chunking (article-aware).
//!
//! Legal documents retrieve best at passage granularity: one numbered
//! article (or heading section) per indexed record keeps BM25 term
//! saturation low and gives every embedding one coherent legal unit. The
//! splitter recognises the common shapes of French legal texts:
//! - `Article L. 121-2`, `ARTICLE PREMIER`, `Art. 5`
//! - structural headings: `TITRE I`, `Chapitre 2`, `Section 3`,
//!   `Sous-section 1`
//! - numbered items: `1.`, `12.3.`, `1.1.`
//! - ALL-CAPS section headers
//!
//! Everything between two headings belongs to the later heading; the
//! nearest structural ancestor (TITRE/CHAPITRE/SECTION) prefixes the
//! anchor so a passage carries its place in the hierarchy. Text without
//! any heading falls back to sentence-aware windows.

/// One indexed passage: where it sits in the document (`anchor`) and its
/// body (without the anchor line - the indexer prepends it to the content
/// so article numbers stay searchable).
#[derive(Debug, Clone)]
pub struct Passage {
    pub anchor: String,
    pub text: String,
}

#[derive(Debug, PartialEq)]
enum Heading {
    /// TITRE / CHAPITRE / SECTION / ALL-CAPS headers - they anchor every
    /// passage below them and persist across passages (ranked, deeper
    /// ranks are pruned when a higher rank reappears).
    Structural(usize),
    /// Article ... / Art. ... / numbered items - reset per passage.
    Leaf,
}

/// Heading detection with structural ranks (livre < partie < titre <
/// ALL-CAPS section header < chapitre < section < sous-section).
fn heading_kind(line: &str) -> Option<Heading> {
    let t = line.trim();
    if t.is_empty() || t.chars().count() > 120 {
        return None;
    }
    let lower = t.to_lowercase();
    for (kw, rank) in [
        ("livre", 0usize),
        ("partie", 1usize),
        ("titre", 2usize),
        ("chapitre", 4usize),
        ("section", 5usize),
        ("sous-section", 6usize),
    ] {
        if lower.starts_with(kw)
            && t[kw.len()..].trim_start().chars().next().is_some_and(|c| {
                c.is_ascii_punctuation()
                    || c.is_numeric()
                    || c == 'i'
                    || c == 'v'
                    || c == 'x'
                    || c.is_uppercase()
            })
        {
            return Some(Heading::Structural(rank));
        }
    }
    // Article L. 121-2 / ARTICLE PREMIER / Art. 5
    if lower.starts_with("article ") || lower.starts_with("art. ") {
        return Some(Heading::Leaf);
    }
    // numbered items: "1." / "12.3." / "1.1 -" / "2)"
    let head: String = t
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == ' ' || *c == ')')
        .collect();
    let core = head.trim();
    if (core.ends_with('.') || core.ends_with(')'))
        && core.chars().any(|c| c.is_ascii_digit())
        && t[head.len()..].trim().chars().count() > 3
    {
        return Some(Heading::Leaf);
    }
    // ALL-CAPS header (letters only + accents/spaces/hyphens, several
    // words) - a named section inside a title: rank above chapitre.
    let letters: Vec<char> = t.chars().filter(|c| c.is_alphabetic()).collect();
    if letters.len() >= 10 && letters.iter().all(|c| !c.is_lowercase()) && t.contains(' ') {
        return Some(Heading::Structural(3));
    }
    None
}

/// Split `text` into passages of at most `max_chars`, honouring article
/// boundaries first and sentence boundaries second.
pub fn passages(text: &str, max_chars: usize) -> Vec<Passage> {
    let max_chars = max_chars.max(64);
    let lines: Vec<&str> = text.lines().collect();
    if lines.iter().all(|l| heading_kind(l).is_none()) {
        return window_fallback(text, max_chars);
    }

    // Structural stack persists across passages (Article 2 still knows it
    // sits under TITRE I); the leaf anchor resets with every passage.
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut leaf: Option<String> = None;
    let mut body = String::new();
    let mut out: Vec<Passage> = Vec::new();
    let flush = |out: &mut Vec<Passage>,
                 stack: &[(usize, String)],
                 leaf: &Option<String>,
                 body: &mut String| {
        if body.trim().is_empty() {
            return;
        }
        let mut anchor_parts: Vec<String> = stack.iter().map(|(_, s)| s.clone()).collect();
        if let Some(l) = leaf {
            anchor_parts.push(l.clone());
        }
        let anchor = if anchor_parts.is_empty() {
            String::from("Préambule")
        } else {
            anchor_parts.join(" › ")
        };
        if body.chars().count() >= max_chars {
            for part in split_long(body, max_chars) {
                out.push(Passage {
                    anchor: anchor.clone(),
                    text: part,
                });
            }
        } else {
            out.push(Passage {
                anchor,
                text: std::mem::take(body),
            });
        }
        body.clear();
    };
    for line in &lines {
        match heading_kind(line) {
            Some(Heading::Structural(rank)) => {
                flush(&mut out, &stack, &leaf, &mut body);
                leaf = None;
                stack.retain(|(r, _)| *r < rank);
                stack.push((rank, line.trim().to_string()));
            }
            Some(Heading::Leaf) => {
                flush(&mut out, &stack, &leaf, &mut body);
                leaf = Some(line.trim().to_string());
            }
            None => {
                body.push_str(line);
                body.push('\n');
            }
        }
    }
    flush(&mut out, &stack, &leaf, &mut body);
    out
}

/// Sentence-aware windows for heading-less text.
fn window_fallback(text: &str, max_chars: usize) -> Vec<Passage> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for sentence in split_sentences(text) {
        if !cur.is_empty() && cur.chars().count() + sentence.chars().count() > max_chars {
            out.push(Passage {
                anchor: String::new(),
                text: std::mem::take(&mut cur),
            });
        }
        cur.push_str(&sentence);
        if cur.chars().count() >= max_chars {
            for part in split_long(&cur, max_chars) {
                out.push(Passage {
                    anchor: String::new(),
                    text: part,
                });
            }
            cur.clear();
        }
    }
    if !cur.trim().is_empty() {
        out.push(Passage {
            anchor: String::new(),
            text: cur,
        });
    }
    out
}

fn split_sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in text.chars() {
        cur.push(c);
        if c == '.' && cur.chars().count() > 1 {
            let prev = cur.chars().rev().nth(1);
            if prev.is_none_or(|p| !p.is_ascii_digit()) {
                out.push(std::mem::take(&mut cur));
            }
        } else if c == '\n' && cur.trim_end().chars().count() > 80 {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

/// Split over-long bodies on sentence boundaries (newline if the body is
/// line-structured, else ". ").
fn split_long(body: &str, max_chars: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for line in body.split_inclusive('\n') {
        if !cur.is_empty() && cur.chars().count() + line.chars().count() > max_chars {
            out.push(std::mem::take(&mut cur));
        }
        if line.chars().count() > max_chars {
            for sentence in split_sentences(line) {
                if cur.chars().count() + sentence.chars().count() > max_chars && !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                cur.push_str(&sentence);
            }
        } else {
            cur.push_str(line);
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODE: &str = "TITRE I\nDISPOSITIONS GÉNÉRALES\n\nChapitre 1er\nArticle 1\nLa loi est la expression de la volonté générale. Elle s'applique à tous.\n\nArticle 2\nNul n'est tenu de faire autre chose que ce que l'ordre juridique établit.\nToute infraction est sanctionnée.";

    #[test]
    fn articles_carry_structural_anchors() {
        let p = passages(CODE, 4000);
        assert_eq!(p.len(), 2, "two articles, one passage each: {p:?}");
        assert_eq!(
            p[0].anchor,
            "TITRE I › DISPOSITIONS GÉNÉRALES › Chapitre 1er › Article 1"
        );
        assert!(p[0].text.contains("volonté générale"));
        assert_eq!(
            p[1].anchor,
            "TITRE I › DISPOSITIONS GÉNÉRALES › Chapitre 1er › Article 2"
        );
    }

    #[test]
    fn oversized_article_splits_on_sentences() {
        let long_body = "Article 1\n".to_string()
            + &"Le contrat produit ses effets entre les parties. ".repeat(60);
        let p = passages(&long_body, 400);
        assert!(p.len() >= 3, "expected several parts: {}", p.len());
        assert!(p.iter().all(|x| x.text.chars().count() <= 600));
        assert!(p.iter().all(|x| x.anchor.ends_with("Article 1")));
    }

    #[test]
    fn headingless_text_falls_back_to_windows() {
        let text = "Phrase un. ".repeat(200);
        let p = passages(&text, 300);
        assert!(p.len() >= 2);
        assert!(p.iter().all(|x| x.text.chars().count() <= 400));
    }

    #[test]
    fn tiny_articles_stay_separate() {
        let text = "Article 1\nVigueur.\nArticle 2\nAbrogation.\nArticle 3\nPublication.\nArticle 4\nEntrée en vigueur l'an neuf.";
        let p = passages(text, 4000);
        assert_eq!(p.len(), 4, "one article per passage: {p:?}");
        assert_eq!(p[2].anchor, "Article 3");
    }

    #[test]
    fn empty_text_has_no_passages() {
        assert!(passages("   \n\n", 500).is_empty());
    }
}
