//! Finds memory that running machines hold more than once, and has the host
//! module hold it once ([`Control::fold`]).
//!
//! It only proposes: the module compares every byte itself, so nothing here,
//! not a hash that collides nor a page that changed since it was read, can
//! change what a machine reads. What this decides is which machines may share
//! at all: those given the same `fold` label, and no others. A machine can
//! time its own writes and so learn that another holds a page it guessed, so
//! machines that do not trust each other must not be given one label.

mod plan;

use std::collections::{BTreeMap, HashMap};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, ensure};
use clap::Parser;
use plan::{Look, Plan};
use virtax_host_module::{Came, Control, Listed, MemoryLayerName, PAGE, Pages};
use virtax_machine::Bytes;

/// Keeps one copy of the memory that machines with the same `fold` label hold alike
#[derive(Parser)]
struct Options {
    /// the most of one processor to use, in percent
    #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=100))]
    cpu: u32,
    /// how long to rest after a look at everything, in seconds
    #[arg(long, default_value_t = 5)]
    rest: u64,
    /// stop after this many looks; without it, go on
    #[arg(long)]
    looks: Option<u64>,
    /// the vx to ask for the machines' labels, set up as for a person
    #[arg(long, default_value = "vx")]
    vx: String,
}

const LABEL: &str = "fold";
/// Read at a time: small, so that a page is proposed soon after it is read.
const AT_ONCE: u64 = 256 * PAGE;

fn main() -> anyhow::Result<()> {
    let options = Options::parse();
    ensure!(
        virtax_host_module::folds(),
        "the loaded host module does not take the fold call"
    );
    let control = Control::open().context("the host module's control")?;
    let mut plans: HashMap<MemoryLayerName, Plan> = HashMap::new();
    let mut look = 0;
    while options.looks.is_none_or(|looks| look < looks) {
        if look > 0 {
            std::thread::sleep(Duration::from_secs(options.rest));
        }
        look += 1;
        // The cluster's API may be away for a moment; the machines are not.
        match groups(&control, &options.vx) {
            Ok(groups) => {
                let told = pass(&control, &groups, &mut plans, options.cpu)?;
                println!("look {look}: {told}");
            }
            Err(error) => eprintln!("look {look}: {error:#}"),
        }
    }
    Ok(())
}

/// The regions of the machines that have the label, by its value.
fn groups(control: &Control, vx: &str) -> anyhow::Result<BTreeMap<String, Vec<Listed>>> {
    let answer = Command::new(vx)
        .args(["machine", "list", "--json"])
        .output()
        .with_context(|| format!("{vx} does not run"))?;
    ensure!(
        answer.status.success(),
        "{vx} machine list: {}",
        String::from_utf8_lossy(&answer.stderr).trim()
    );
    let labels = labels(&answer.stdout)?;
    let listed = control
        .regions()?
        .ok_or_else(|| anyhow!("the host module does not list its regions"))?;
    let mut groups: BTreeMap<String, Vec<Listed>> = BTreeMap::new();
    for region in listed.into_iter().filter(|region| region.taken) {
        // The worker names a machine's own layer after it: ID.NUMBER.
        let own = region.own.to_string();
        let machine = own.split('.').next().unwrap_or_default();
        if let Some(group) = labels.get(machine) {
            groups.entry(group.clone()).or_default().push(region);
        }
    }
    for regions in groups.values_mut() {
        // The same machine is looked at first each time, so its copy is the one kept.
        regions.sort_by_key(|region| region.own.to_string());
    }
    Ok(groups)
}

/// Each machine's `fold` label, by the machine's ID.
fn labels(list: &[u8]) -> anyhow::Result<HashMap<String, String>> {
    let list: serde_json::Value =
        serde_json::from_slice(list).context("the list of machines is not JSON")?;
    let machines = list["machines"]
        .as_array()
        .context("the answer holds no list of machines")?;
    Ok(machines
        .iter()
        .filter_map(|machine| {
            let group = machine["labels"][LABEL].as_str()?;
            let id = machine["id"].as_str()?;
            (!group.is_empty()).then(|| (id.to_owned(), group.to_owned()))
        })
        .collect())
}

#[derive(Default)]
struct Told {
    machines: usize,
    read: u64,
    folded: u64,
    already: u64,
    zeros: u64,
    differs: u64,
    busy: u64,
    working: Duration,
    took: Duration,
    in_memory: u64,
}

impl std::fmt::Display for Told {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mib = |pages: u64| pages * PAGE / (1 << 20);
        write!(
            f,
            "{} machines, {} MiB read in {:.1} s ({:.1} s of work); folded now {} MiB and {} MiB of zeros, folded before {} MiB, changed meanwhile {}, busy {}; the host holds {} MiB",
            self.machines,
            mib(self.read),
            self.took.as_secs_f64(),
            self.working.as_secs_f64(),
            mib(self.folded),
            mib(self.zeros),
            mib(self.already),
            self.differs,
            self.busy,
            self.in_memory >> 20,
        )
    }
}

fn pass(
    control: &Control,
    groups: &BTreeMap<String, Vec<Listed>>,
    plans: &mut HashMap<MemoryLayerName, Plan>,
    cpu: u32,
) -> anyhow::Result<Told> {
    let started = Instant::now();
    let mut told = Told::default();
    // A machine that is gone, or whose own layer a capture froze, starts over.
    plans.retain(|own, _| groups.values().flatten().any(|region| region.own == *own));
    let mut buffer = vec![0u8; usize::try_from(AT_ONCE)?];
    for regions in groups.values() {
        let mut look = Look::default();
        for (at, region) in regions.iter().enumerate() {
            let Ok(runs) = control.holds(&region.own)? else {
                continue;
            };
            told.machines += 1;
            let plan = plans
                .entry(region.own.clone())
                .or_insert_with(|| Plan::of(region.size.0 / PAGE));
            for run in runs {
                let end = (run.from.0 + run.size.0).min(region.size.0);
                let mut from = run.from.0;
                while from < end {
                    let working = Instant::now();
                    let size = AT_ONCE.min(end - from);
                    let into = &mut buffer[..usize::try_from(size)?];
                    let pages = Pages {
                        from: Bytes(from),
                        size: Bytes(size),
                    };
                    // What the module leaves out, since it holds no memory for it.
                    let Ok(blank) = control.read(&region.region, pages, into)? else {
                        break;
                    };
                    let blank: Vec<_> = blank
                        .iter()
                        .map(|run| run.from.0 / PAGE..(run.from.0 + run.size.0) / PAGE)
                        .collect();
                    told.read += size / PAGE;
                    for (index, page) in
                        (from / PAGE..).zip(into.as_chunks::<{ PAGE as usize }>().0)
                    {
                        if !blank.iter().any(|run| run.contains(&index)) {
                            look.at(plan, at, u32::try_from(index)?, page);
                        }
                    }
                    for (kept, pairs) in look.proposed() {
                        let zeros = kept.is_none();
                        let kept = kept.map_or(&region.own, |kept| &regions[kept].own);
                        // One of the two went meanwhile: the next look knows.
                        let Ok(answers) = control.fold(kept, &region.own, &pairs)? else {
                            continue;
                        };
                        for came in answers {
                            *match came {
                                Came::Folded if zeros => &mut told.zeros,
                                Came::Folded => &mut told.folded,
                                Came::Already => &mut told.already,
                                Came::Differs => &mut told.differs,
                                Came::Busy => &mut told.busy,
                            } += 1;
                        }
                    }
                    from += size;
                    let worked = working.elapsed();
                    told.working += worked;
                    std::thread::sleep(worked * (100 - cpu) / cpu);
                }
            }
        }
    }
    told.took = started.elapsed();
    told.in_memory = control.held()?.in_memory.0;
    Ok(told)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_machine_with_the_label_is_in_a_group() {
        let list = br#"{"machines":[
            {"id":"mch_a","labels":{"fold":"team"}},
            {"id":"mch_b","labels":{}},
            {"id":"mch_c","labels":{"fold":""}},
            {"id":"mch_d"}
        ]}"#;
        let found = labels(list).expect("the list is read");
        assert_eq!(found, HashMap::from([("mch_a".into(), "team".into())]));
        assert!(labels(b"[]").is_err());
    }
}
