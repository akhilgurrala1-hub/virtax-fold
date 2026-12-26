use std::collections::HashMap;

use xxhash_rust::xxh3::xxh3_64;

/// A hash of each of one machine's pages as the last look saw it, or `UNSEEN`.
pub(crate) struct Plan {
    last: Vec<u64>,
}

const UNSEEN: u64 = 0;

impl Plan {
    pub(crate) fn of(pages: u64) -> Self {
        Self {
            last: vec![UNSEEN; usize::try_from(pages).unwrap_or(0)],
        }
    }
}

/// The page to keep, or none where the page is all zeros, and the page that
/// is to be the same one.
type Pair = (Option<u32>, u32);

/// One look at the machines of a group, which keeps, of the pages with the
/// same bytes, the first it sees.
#[derive(Default)]
pub(crate) struct Look {
    kept: HashMap<u64, (usize, u32)>,
    pairs: HashMap<Option<usize>, Vec<Pair>>,
}

impl Look {
    /// Takes in page `index` of the machine that is `at` in its group. A page
    /// is proposed only once two looks saw the same bytes: one that keeps
    /// changing would be copied again right after it was folded.
    pub(crate) fn at(&mut self, plan: &mut Plan, at: usize, index: u32, page: &[u8]) {
        let hash = xxh3_64(page);
        let Some(last) = plan.last.get_mut(index as usize) else {
            return;
        };
        if std::mem::replace(last, hash) != hash || hash == UNSEEN {
            return;
        }
        if page.iter().all(|byte| *byte == 0) {
            self.pairs.entry(None).or_default().push((None, index));
            return;
        }
        match self.kept.get(&hash) {
            Some(&(kept, from)) => self
                .pairs
                .entry(Some(kept))
                .or_default()
                .push((Some(from), index)),
            None => {
                self.kept.insert(hash, (at, index));
            }
        }
    }

    /// What was found since last asked, by the machine whose pages are kept.
    pub(crate) fn proposed(&mut self) -> Vec<(Option<usize>, Vec<Pair>)> {
        self.pairs.drain().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_seen_alike_twice_are_proposed_and_pages_that_change_are_not() {
        let (mut one, mut two) = (Plan::of(4), Plan::of(4));
        let (same, zeros) = ([7u8; 4096], [0u8; 4096]);
        for (round, wanted) in [0, 3].into_iter().enumerate() {
            let mut look = Look::default();
            let changing = [u8::try_from(round).expect("small") + 1; 4096];
            look.at(&mut one, 0, 0, &same);
            look.at(&mut one, 0, 1, &changing);
            assert_eq!(look.proposed(), vec![], "one page is no pair");
            look.at(&mut two, 1, 1, &changing);
            look.at(&mut two, 1, 2, &same);
            look.at(&mut two, 1, 3, &same);
            look.at(&mut two, 1, 0, &zeros);
            look.at(&mut two, 1, 9, &same);
            let mut proposed = look.proposed();
            proposed.sort();
            let count: usize = proposed.iter().map(|(_, pairs)| pairs.len()).sum();
            assert_eq!(count, wanted, "look {round}");
            if wanted > 0 {
                assert_eq!(
                    proposed,
                    vec![
                        (None, vec![(None, 0)]),
                        (Some(0), vec![(Some(0), 2), (Some(0), 3)]),
                    ]
                );
            }
        }
    }
}
