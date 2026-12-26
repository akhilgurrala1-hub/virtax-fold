use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use virtax_host_module::{Came, Control, MemoryLayerName, PAGE, Region};

use virtax_machine::Bytes;

use crate::away::{File, pattern, put_away, reads_as};
use crate::common::{Base, forgotten, freeze, frozen_layer, mapped, pages, removed};
use crate::mapping::Mapping;

const PAGES: u64 = 256;
const MIB: u64 = 1 << 20;

fn fill(mapping: &Mapping, tag: u64, index: u64) {
    let from = pattern(tag, index);
    let to = mapping.address().0 as usize + usize::try_from(index * PAGE).unwrap();
    for (word, bytes) in from.chunks(8).enumerate() {
        // SAFETY: the page lies inside the live, writable mapping, and to is a multiple of 8.
        unsafe {
            ((to + word * 8) as *mut u64)
                .write_volatile(u64::from_ne_bytes(bytes.try_into().unwrap()));
        }
    }
}

/// Two machines that wrote the same bytes on every page, each its own copy.
fn twins(control: &Control, count: usize, pages: u64, label: &str) -> Vec<(Region, Mapping)> {
    (0..count)
        .map(|at| {
            let name = format!("fold-{label}-{at}-{}", std::process::id());
            let (region, mapping) = mapped(control, pages, &[], &name);
            for index in 0..pages {
                fill(&mapping, 1, index);
            }
            (region, mapping)
        })
        .collect()
}

fn all(pages: u64) -> Vec<(Option<u32>, u32)> {
    (0..u32::try_from(pages).unwrap())
        .map(|index| (Some(index), index))
        .collect()
}

fn folded(control: &Control, from: &Region, into: &Region, pairs: &[(Option<u32>, u32)]) -> usize {
    control
        .fold(&from.chain.own, &into.chain.own, pairs)
        .unwrap()
        .unwrap()
        .iter()
        .filter(|came| **came == Came::Folded)
        .count()
}

fn in_memory(control: &Control) -> u64 {
    control.held().unwrap().in_memory.0 / PAGE
}

#[test]
#[ignore = "needs root and the host module loaded"]
fn two_machines_pages_of_the_same_bytes_become_one_and_a_write_to_either_leaves_the_other() {
    let control = crate::common::open().unwrap();
    let before = in_memory(&control);
    let made = twins(&control, 2, PAGES, "two");
    assert_eq!(in_memory(&control) - before, 2 * PAGES);
    let (one, two) = (&made[0], &made[1]);
    assert_ne!(one.1.frame(3), two.1.frame(3));
    assert_eq!(
        folded(&control, &one.0, &two.0, &all(PAGES)),
        PAGES as usize
    );
    assert_eq!(in_memory(&control) - before, PAGES, "each page held once");
    for index in 0..PAGES {
        assert!(reads_as(one.1.page(index), 1, index), "page {index}");
        assert!(reads_as(two.1.page(index), 1, index), "page {index}");
        assert_eq!(one.1.frame(index), two.1.frame(index), "page {index}");
    }
    assert_eq!(
        control
            .fold(&one.0.chain.own, &two.0.chain.own, &[(Some(0), 0)])
            .unwrap(),
        Ok(vec![Came::Already])
    );
    // Mapped to read by both now: a write goes by the way of a present page.
    for index in (0..PAGES).step_by(2) {
        fill(&two.1, 2, index);
    }
    for index in (1..PAGES).step_by(2) {
        fill(&one.1, 3, index);
    }
    for index in 0..PAGES {
        let (of_one, of_two) = if index % 2 == 0 { (1, 2) } else { (3, 1) };
        assert!(reads_as(one.1.page(index), of_one, index), "page {index}");
        assert!(reads_as(two.1.page(index), of_two, index), "page {index}");
    }
    assert_eq!(in_memory(&control) - before, 2 * PAGES);
    removed(&control, made);
    assert_eq!(in_memory(&control), before);
}

#[test]
#[ignore = "needs root and the host module loaded"]
fn a_folded_pages_last_machine_goes_on_with_it_and_a_machine_removed_leaves_the_other_its_bytes() {
    let control = crate::common::open().unwrap();
    let before = in_memory(&control);
    let mut made = twins(&control, 3, PAGES, "last");
    for other in [1, 2] {
        assert_eq!(
            folded(&control, &made[0].0, &made[other].0, &all(PAGES)),
            PAGES as usize
        );
    }
    assert_eq!(in_memory(&control) - before, PAGES, "three have one copy");
    let last = made.pop().unwrap();
    removed(&control, made);
    assert_eq!(in_memory(&control) - before, PAGES);
    for index in 0..PAGES {
        assert!(reads_as(last.1.page(index), 1, index), "page {index}");
        fill(&last.1, 4, index);
        assert!(reads_as(last.1.page(index), 4, index), "page {index}");
    }
    assert_eq!(
        in_memory(&control) - before,
        PAGES,
        "no copy is left behind"
    );
    removed(&control, vec![last]);
    assert_eq!(in_memory(&control), before);
}

#[test]
#[ignore = "needs root and the host module loaded"]
fn a_pair_that_is_not_the_same_or_not_there_changes_nothing() {
    let control = crate::common::open().unwrap();
    let made = twins(&control, 2, PAGES, "differs");
    let (one, two) = (&made[0], &made[1]);
    // One byte, the page's last but none a hash of its start would see.
    let at = two.1.address().0 as usize + PAGE as usize - 1;
    // SAFETY: the byte lies inside the live, writable mapping.
    unsafe { (at as *mut u8).write_volatile((at as *mut u8).read_volatile() ^ 1) };
    let frame = two.1.frame(0);
    let end = u32::try_from(PAGES).unwrap();
    assert_eq!(
        control
            .fold(
                &one.0.chain.own,
                &two.0.chain.own,
                &[
                    (Some(0), 0),
                    (Some(1), 2),
                    (None, 3),
                    (Some(end), 4),
                    (Some(4), end),
                    (Some(u32::MAX - 1), 4),
                    (Some(5), 5),
                ],
            )
            .unwrap(),
        Ok(vec![
            Came::Differs,
            Came::Differs,
            Came::Differs,
            Came::Busy,
            Came::Busy,
            Came::Busy,
            Came::Folded,
        ])
    );
    assert_eq!(two.1.frame(0), frame);
    let missing = MemoryLayerName::try_from("fold-no-such-layer").unwrap();
    assert!(
        control
            .fold(&missing, &two.0.chain.own, &[(Some(0), 0)])
            .unwrap()
            .is_err()
    );
    assert_eq!(folded(&control, &one.0, &two.0, &[]), 0);
    removed(&control, made);
}

#[test]
#[ignore = "needs root and the host module loaded"]
fn pages_of_one_machine_fold_together_and_pages_of_zeros_hold_no_memory() {
    let control = crate::common::open().unwrap();
    let before = in_memory(&control);
    let (region, mapping) = mapped(
        &control,
        PAGES,
        &[],
        &format!("fold-one-{}", std::process::id()),
    );
    for index in 0..PAGES {
        mapping.write(index, if index < 128 { 7 } else { 0 });
    }
    let same: Vec<_> = (1..128).map(|index| (Some(0), index)).collect();
    assert_eq!(folded(&control, &region, &region, &same), 127);
    let zeros: Vec<_> = (128..256).map(|index| (None, index)).collect();
    assert_eq!(folded(&control, &region, &region, &zeros), 128);
    assert_eq!(in_memory(&control) - before, 1);
    for index in 0..PAGES {
        assert_eq!(mapping.page(index)[100], if index < 128 { 7 } else { 0 });
    }
    mapping.write(5, 9);
    mapping.write(200, 9);
    for index in 0..PAGES {
        let wanted = match index {
            5 | 200 => 9,
            0..128 => 7,
            _ => 0,
        };
        assert_eq!(mapping.page(index)[100], wanted, "page {index}");
    }
    assert_eq!(in_memory(&control) - before, 3);
    removed(&control, vec![(region, mapping)]);
    assert_eq!(in_memory(&control), before);
}

/// A move sends what `written` tells: a page folded before it was told is
/// told still, and a write after the fold is told too.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_folded_page_is_told_as_written_exactly_when_its_machine_wrote_it() {
    let control = crate::common::open().unwrap();
    let made = twins(&control, 2, PAGES, "told");
    let told =
        |region: &Region| pages(&control.written(&region.name, region.size).unwrap().unwrap());
    assert_eq!(told(&made[0].0), vec![(0, PAGES)]);
    folded(&control, &made[0].0, &made[1].0, &all(PAGES));
    assert_eq!(told(&made[0].0), vec![], "a fold is no write");
    assert_eq!(told(&made[1].0), vec![(0, PAGES)], "nor does it hide one");
    fill(&made[1].1, 2, 9);
    assert_eq!(told(&made[1].0), vec![(9, 1)]);
    assert_eq!(told(&made[0].0), vec![]);
    removed(&control, made);
}

#[test]
#[ignore = "needs root and the host module loaded"]
fn a_layer_frozen_after_its_pages_were_folded_keeps_them_for_the_machines_over_it() {
    let control = crate::common::open().unwrap();
    let mut made = twins(&control, 2, PAGES, "frozen");
    assert_eq!(
        folded(&control, &made[0].0, &made[1].0, &all(PAGES)),
        PAGES as usize
    );
    made[1].0 = freeze(&control, &made[1].0);
    let frozen = frozen_layer(&made[1].0);
    let child = mapped(
        &control,
        PAGES,
        std::slice::from_ref(&frozen),
        &format!("fold-child-{}", std::process::id()),
    );
    for index in 0..PAGES {
        fill(&made[0].1, 5, index);
        if index % 2 == 0 {
            fill(&made[1].1, 6, index);
        }
        if index % 3 == 0 {
            fill(&child.1, 7, index);
        }
    }
    for index in 0..PAGES {
        let of_parent = if index % 2 == 0 { 6 } else { 1 };
        let of_child = if index % 3 == 0 { 7 } else { 1 };
        assert!(reads_as(made[0].1.page(index), 5, index));
        assert!(reads_as(made[1].1.page(index), of_parent, index));
        assert!(reads_as(child.1.page(index), of_child, index));
    }
    // A frozen layer's page folds as any, under every machine that sees it.
    let left = twins(&control, 1, PAGES, "later").pop().unwrap();
    let came = control
        .fold(&left.0.chain.own, &frozen, &all(PAGES))
        .unwrap()
        .unwrap();
    assert!(came.iter().all(|came| *came == Came::Folded), "{came:?}");
    for index in 0..PAGES {
        fill(&left.1, 8, index);
        let of_child = if index % 3 == 0 { 7 } else { 1 };
        assert!(reads_as(child.1.page(index), of_child, index));
    }
    made.push(child);
    made.push(left);
    removed(&control, made);
    forgotten(&control, [&frozen]);
}

/// A page a layer reads from a file is no page the module may let go of.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_layer_of_a_file_is_not_folded() {
    let control = crate::common::open().unwrap();
    let base = Base::imported(&control, "fold-base", PAGES);
    let made = mapped(
        &control,
        PAGES,
        std::slice::from_ref(&base.layer),
        &format!("fold-over-file-{}", std::process::id()),
    );
    let _ = made.1.page(0)[0];
    made.1.write(0, made.1.page(0)[100]);
    assert_eq!(
        control
            .fold(&base.layer, &made.0.chain.own, &[(Some(0), 0)])
            .unwrap(),
        Ok(vec![Came::Busy])
    );
    removed(&control, vec![made]);
    base.forgotten(&control);
}

/// Both machines' entries of a folded page go out and come back, some from
/// the pages still being written: neither may then write the other's.
#[test]
#[ignore = "needs root and the host module loaded"]
fn folded_pages_put_away_come_back_to_each_machine_as_its_own() {
    const MANY: u64 = 8 * MIB / PAGE;
    let control = crate::common::open().unwrap();
    let file = File::made("fold-away", 128 * MIB);
    let made = twins(&control, 2, MANY, "away");
    let mut version = [1u64; 2];
    let away = put_away(&control, &file, 2 * MIB);
    for round in 0..12u64 {
        // Everything is read, so everything is in memory to be folded.
        control.put_away(Some(&file.host()), None).unwrap();
        for index in 0..MANY {
            assert!(reads_as(made[0].1.page(index), version[0], index));
            assert!(reads_as(made[1].1.page(index), version[1], index));
        }
        let same = folded(&control, &made[0].0, &made[1].0, &all(MANY)) as u64;
        assert!(same > MANY * 9 / 10, "round {round}: {same} folded");
        control
            .put_away(Some(&file.host()), Some(Bytes(2 * MIB)))
            .unwrap();
        if round % 3 != 0 {
            std::thread::sleep(Duration::from_millis(round * 20));
        }
        let writes = usize::try_from(round % 2).unwrap();
        version[writes] = 100 + round;
        for index in 0..MANY {
            fill(&made[writes].1, version[writes], index);
        }
        for index in 0..MANY {
            for (at, (_, mapping)) in made.iter().enumerate() {
                assert!(
                    reads_as(mapping.page(index), version[at], index),
                    "round {round}, machine {at}, page {index}"
                );
            }
        }
        for index in 0..MANY {
            fill(&made[1 - writes].1, version[writes], index);
        }
        version[1 - writes] = version[writes];
    }
    assert!(control.held().unwrap().put_away.0 > 0);
    removed(&control, made);
    drop(away);
}

/// Threads write their own machines' pages and check each before they write
/// it again, while two folders fold every machine with every other, a third
/// thread asks what was written and orders pages put away, and all that for
/// long enough that each meets each. A page one machine wrote is never
/// another's: not one byte.
#[test]
#[ignore = "needs root and the host module loaded"]
fn folding_while_machines_write_never_gives_one_machine_a_byte_of_another() {
    const MACHINES: usize = 4;
    let seconds = std::env::var("VIRTAX_TRY_FOLD_SECONDS")
        .ok()
        .and_then(|seconds| seconds.parse().ok())
        .unwrap_or(20);
    let control = crate::common::open().unwrap();
    let before = in_memory(&control);
    let file = File::made("fold-stress", 64 * MIB);
    let made = twins(&control, MACHINES, PAGES, "stress");
    let away = put_away(&control, &file, MIB);
    let stop = AtomicBool::new(false);
    let (writes, folds) = (AtomicU64::new(0), AtomicU64::new(0));
    let regions: Vec<&Region> = made.iter().map(|(region, _)| region).collect();
    std::thread::scope(|scope| {
        let (stop, writes, folds) = (&stop, &writes, &folds);
        let (control, file) = (&*control, &file);
        let regions = &regions;
        for (machine, one) in made.iter().enumerate() {
            for half in 0..2u64 {
                let address = one.1.address();
                scope.spawn(move || {
                    let address = address;
                    let mapped = address.0 as usize;
                    let half_pages = PAGES / 2;
                    let mut tags = vec![1u64; usize::try_from(half_pages).unwrap()];
                    let mut dice = 0x9e37_79b9_7f4a_7c15u64 ^ (machine as u64 * 2 + half);
                    while !stop.load(Ordering::Relaxed) {
                        dice ^= dice << 13;
                        dice ^= dice >> 7;
                        dice ^= dice << 17;
                        let slot = dice % half_pages;
                        let index = half * half_pages + slot;
                        let at = mapped + usize::try_from(index * PAGE).unwrap();
                        let tag = &mut tags[usize::try_from(slot).unwrap()];
                        // SAFETY: only this thread writes the page, which lies inside the live mapping.
                        let page =
                            unsafe { std::slice::from_raw_parts(at as *const u8, PAGE as usize) };
                        if !reads_as(page, *tag, index) {
                            stop.store(true, Ordering::Relaxed);
                            panic!("machine {machine}, page {index} is not as it was written");
                        }
                        // Few tags, so that machines often hold the same bytes.
                        *tag = 1 + (dice >> 32) % 3;
                        for (word, bytes) in pattern(*tag, index).chunks(8).enumerate() {
                            // SAFETY: as above.
                            unsafe {
                                ((at + word * 8) as *mut u64)
                                    .write_volatile(u64::from_ne_bytes(bytes.try_into().unwrap()));
                            }
                        }
                        writes.fetch_add(1, Ordering::Relaxed);
                    }
                });
            }
        }
        for folder in 0..2 {
            scope.spawn(move || {
                let pairs = all(PAGES);
                while !stop.load(Ordering::Relaxed) {
                    for from in 0..MACHINES {
                        let into = (from + 1 + folder) % MACHINES;
                        let came = folded(control, regions[from], regions[into], &pairs);
                        folds.fetch_add(came as u64, Ordering::Relaxed);
                    }
                }
            });
        }
        scope.spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                control
                    .put_away(Some(&file.host()), Some(Bytes(MIB)))
                    .unwrap();
                for region in regions {
                    control.written(&region.name, region.size).unwrap().unwrap();
                }
                std::thread::sleep(Duration::from_millis(30));
                control.put_away(Some(&file.host()), None).unwrap();
                std::thread::sleep(Duration::from_millis(30));
            }
        });
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(seconds) && !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(50));
        }
        stop.store(true, Ordering::Relaxed);
    });
    let (writes, folds) = (writes.into_inner(), folds.into_inner());
    println!("virtax-try: {writes} pages written and {folds} folded in {seconds} s, no byte wrong");
    assert!(
        writes > 1000 && folds > 1000,
        "{writes} writes, {folds} folds"
    );
    removed(&control, made);
    drop(away);
    assert_eq!(in_memory(&control), before, "every page is given back once");
}

/// What folding costs a machine that writes to the page after all, beside
/// what a fork pays anyway for its first write to a page of its point.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_first_write_to_a_folded_page_costs_about_what_one_to_a_shared_layer_does() {
    let control = crate::common::open().unwrap();
    // The best of a few rounds: in the first ones the VM touches memory it never had, which costs more than either write.
    let rounds: Vec<[u64; 4]> = (0..6).map(|_| costs(&control)).collect();
    let [fold, of_folded, of_fork, after] =
        std::array::from_fn(|which| rounds.iter().map(|round| round[which]).min().unwrap());
    println!(
        "virtax-try: a fold takes {fold} ns a page; a first write to a folded page {of_folded} ns, to a page of a shared layer {of_fork} ns, a write after that {after} ns"
    );
    assert!(
        of_folded < of_fork * 2,
        "{of_folded} ns against {of_fork} ns"
    );
}

/// The ns a page that a fold, a first write to a folded page, one to a page of a shared layer and a write after that take.
fn costs(control: &Control) -> [u64; 4] {
    const MANY: u64 = 64 * MIB / PAGE;
    let mut made = twins(control, 2, MANY, "cost");
    let each = |mapping: &Mapping| {
        let started = Instant::now();
        for index in 0..MANY {
            mapping.write(index, 9);
        }
        started.elapsed().as_nanos() as u64 / MANY
    };
    let read = |mapping: &Mapping| {
        for index in 0..MANY {
            assert!(mapping.page(index)[0] == pattern(1, index)[0]);
        }
    };
    made[0].0 = freeze(control, &made[0].0);
    let frozen = frozen_layer(&made[0].0);
    let fork = mapped(
        control,
        MANY,
        std::slice::from_ref(&frozen),
        &format!("fold-cost-fork-{}", std::process::id()),
    );
    let (base, twin) = (twins(control, 1, MANY, "cost-base"), &made[1]);
    let started = Instant::now();
    let came = folded(control, &base[0].0, &twin.0, &all(MANY));
    let fold = started.elapsed().as_nanos() as u64 / MANY;
    assert_eq!(came as u64, MANY);
    read(&fork.1);
    read(&twin.1);
    let (of_fork, of_folded) = (each(&fork.1), each(&twin.1));
    let after = each(&twin.1);
    made.push(fork);
    made.extend(base);
    removed(control, made);
    forgotten(control, [&frozen]);
    [fold, of_folded, of_fork, after]
}
