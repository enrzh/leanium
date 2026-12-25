//! Names that many records of an index share, by number.

use std::collections::HashMap;

/// Drops the names that no record uses, and numbers the others again. `used` are the numbers in
/// all records.
pub(crate) fn compact<'a>(names: &mut Vec<String>, ids: &mut HashMap<String, u32>, used: impl Iterator<Item = &'a mut u32>) {
    let mut moved: Vec<Option<u32>> = vec![None; names.len()];
    let mut kept = Vec::new();
    for id in used {
        let old = *id as usize;
        let (Some(to), Some(name)) = (moved.get_mut(old), names.get_mut(old)) else { continue };
        *id = *to.get_or_insert_with(|| {
            kept.push(std::mem::take(name));
            kept.len() as u32 - 1
        });
    }
    *ids = kept.iter().cloned().zip(0..).collect();
    *names = kept;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_used_names_stay() {
        let mut names: Vec<String> = ["a", "b", "c", "d"].map(String::from).to_vec();
        let mut ids: HashMap<String, u32> = names.iter().cloned().zip(0..).collect();
        let mut used = [3, 1, 3, 9];
        compact(&mut names, &mut ids, used.iter_mut());
        assert_eq!((names, used), (vec!["d".to_string(), "b".to_string()], [0, 1, 0, 9]));
        assert_eq!((ids.len(), ids["d"], ids["b"]), (2, 0, 1));
    }
}
