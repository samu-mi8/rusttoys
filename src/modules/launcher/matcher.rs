//! Ranking of app names against the typed query.
//!
//! Tiers, best first: exact name, name prefix, word prefix, initials ("vsc" ->
//! Visual Studio Code), substring, in-order subsequence. Callers add a usage boost.

/// Lowercases and strips the most common Latin accents, so "e" finds "è".
pub fn normalize(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'à' | 'á' | 'â' | 'ä' | 'ã' | 'å' => 'a',
            'è' | 'é' | 'ê' | 'ë' => 'e',
            'ì' | 'í' | 'î' | 'ï' => 'i',
            'ò' | 'ó' | 'ô' | 'ö' | 'õ' => 'o',
            'ù' | 'ú' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            'ñ' => 'n',
            c => c,
        })
        .collect()
}

/// First letter of every word of an already-normalized name.
pub fn initials(name: &str) -> String {
    name.split(|c: char| !c.is_alphanumeric())
        .filter_map(|w| w.chars().next())
        .collect()
}

/// Score of `name` (normalized) for `q` (normalized, non-empty); 0 means no match.
pub fn score(q: &str, name: &str, name_initials: &str) -> u32 {
    if name == q {
        return 1000;
    }
    if name.starts_with(q) {
        return 900 - (name.len() - q.len()).min(100) as u32;
    }
    let words = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty());
    if words.into_iter().any(|w| w.starts_with(q)) {
        return 700 - (name.len() - q.len()).min(100) as u32;
    }
    if q.chars().count() >= 2 && name_initials.starts_with(q) {
        return 600;
    }
    if let Some(pos) = name.find(q) {
        return 450 - (pos as u32).min(100);
    }
    subsequence(q, name)
}

/// Largest skip allowed between two matched characters: wider spreads match nearly
/// anything ("note" would find "Node.js website") and only add noise.
const MAX_GAP: u32 = 3;

/// In-order character match, rewarding consecutive runs. 0 if not all chars appear.
fn subsequence(q: &str, name: &str) -> u32 {
    // Start at the first word that begins with the query's first character.
    let first = q.chars().next().unwrap_or_default();
    let mut prev = ' ';
    let Some(start) = name.char_indices().find_map(|(i, c)| {
        let word_start = !prev.is_alphanumeric();
        prev = c;
        (word_start && c == first).then_some(i)
    }) else {
        return 0;
    };
    let mut chars = name[start..].chars();
    let mut score = 100u32;
    let mut run = 0u32;
    for (n, qc) in q.chars().enumerate() {
        let mut gap = 0;
        loop {
            match chars.next() {
                Some(c) if c == qc => break,
                Some(_) => gap += 1,
                None => return 0,
            }
        }
        // The first character may start anywhere; later ones must stay close.
        if n > 0 && gap > MAX_GAP {
            return 0;
        }
        if gap == 0 {
            run += 1;
            score += 5 * run;
        } else {
            run = 0;
            score = score.saturating_sub(gap.min(10));
        }
    }
    score.clamp(1, 300)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(q: &str, name: &str) -> u32 {
        let n = normalize(name);
        score(&normalize(q), &n, &initials(&n))
    }

    #[test]
    fn tiers_are_ordered() {
        assert!(s("code", "Code") > s("code", "Codec Tool"));
        assert!(s("cod", "Codec Tool") > s("stu", "Visual Studio Code"));
        assert!(s("stu", "Visual Studio Code") > s("vsc", "Visual Studio Code"));
        assert!(s("vsc", "Visual Studio Code") > s("udio", "Visual Studio Code"));
        assert!(s("udio", "Visual Studio Code") > s("vstd", "Visual Studio Code"));
        assert_eq!(s("xyz", "Visual Studio Code"), 0);
    }

    #[test]
    fn scattered_subsequences_are_rejected() {
        assert_eq!(s("note", "Node.js website"), 0);
        assert_eq!(s("note", "iMazing Converter"), 0);
        assert_eq!(s("note", "House Design Software"), 0);
        assert!(s("note", "Nicotine+") > 0);
        assert!(s("ntpd", "Notepad") > 0);
    }

    #[test]
    fn accents_are_ignored() {
        assert_eq!(normalize("Impostazioni Città"), "impostazioni citta");
        assert!(s("citta", "Città") > 0);
    }
}
