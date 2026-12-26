# Fold: running machines share identical memory again

Virtax starts a machine from a point in a fraction of a second because the new machine shares the point's memory. That sharing only ever goes down. Every page a machine writes becomes its own for good, even when the machine beside it writes the very same bytes: the same packages installed, the same model loaded, the same build run.

[![Free memory during a recorded run: it falls while five machines install NumPy and jumps back up when Fold runs](https://raw.githubusercontent.com/akhilgurrala1-hub/virtax-fold/video/run.jpg)](https://github.com/akhilgurrala1-hub/virtax-fold/blob/video/fold.mp4)

[Watch the video](https://github.com/akhilgurrala1-hub/virtax-fold/blob/video/fold.mp4) (1 min 43 s; the picture is from the recorded run in it).

Fold brings those pages back together **while the machines run**. Five forks that each install pandas and scikit-learn:

| | memory the server holds |
|---|---:|
| before | 3442 MiB |
| after two looks, 28 s | **1487 MiB** (57% less) |

Every machine then read back every file it had installed, by SHA-256: all as before. Each wrote 64 MiB of its own, everything was folded and read once more, and it still was. Five forks that install only NumPy go from 1128 to 564 MiB, and Linux's own `MemAvailable` rises by 511 MiB as they are folded.

## What is new

- **A `fold` call in Virtax's host module** ([`fold.zig`](worker/kernel/zig/fold.zig), [`store.c`](worker/kernel/c/store.c), [`page.c`](worker/kernel/c/page.c)). It takes pairs of pages of any two memory layers and has each pair held once. A later write copies the page first, so machines never see each other.
- **`virtax-fold`** ([`worker/fold`](worker/fold)), a program that finds the pairs: it reads the memory machines own, hashes it, and proposes pages that stayed the same between two looks. It keeps to a processor budget.

Linux has a feature for this, KSM, but it only works on ordinary anonymous memory. A Virtax machine's memory is a mapping of Virtax's own module, which KSM passes over. That is why this had to be built in the module.

## Why it is safe

**User space only proposes.** The module compares all 4096 bytes itself, with both pages out of every machine's reach, and only then lets one go. A hash that collides, a page that changed a moment ago or a hostile proposal changes nothing.

1. *Seal the page that stays.* Take it out of every machine that can reach it, and check that nothing else refers to it.
2. *Compare, take the other page out of reach too, and compare again.*
3. *Swap.* Both layers now hold one page, marked as folded.

The mark is never taken off. A folded page's bytes never change again, even when one machine is left holding it: every write goes to a copy. An earlier version took the mark off for the last holder, and re-reading it turned up a case where two machines could end up writing to one page. Now that case cannot be written down.

**Sharing is off unless asked for.** A machine can time its own writes and learn that another holds a page it guessed. So only machines given the same label, `fold=NAME`, ever share. Give one label only to machines that may know that about each other.

## Run it

You need a single-node Virtax 0.1.21 server of your own and what [CONTRIBUTING.md](CONTRIBUTING.md) lists for building the host module.

```sh
worker/fold/bench/install                       # builds the module and swaps it in; this stops the machines there
cargo build --release -p virtax-fold

vx machine create … --label fold=ci             # each machine that may share
sudo --preserve-env=VIRTAX_API,VIRTAX_API_KEY target/release/virtax-fold --vx "$(command -v vx)"

worker/fold/bench/run 5                         # the measurement above, with its checks
```

The rest of Virtax is unchanged: its released 0.1.21 worker runs on this module as it is.

## Tests

- Ten new tests in [`tests/memory/fold.rs`](worker/kernel/tests/memory/fold.rs), run in a throwaway VM: writes to folded pages, freezing, removing and putting away machines that hold them, and what the dirty-page record for live moves says.
- One of them has machines write at random while their pages are folded, and checks every byte: 802,233 pages written and 275,665 folded in 20 s here, 234,802 and 18,196 on a two-processor AMD machine, no byte wrong on either.
- Virtax's own suite for the module: all 102 pass on x86-64. On my arm64 server 101 do. The other, `giving_up_a_large_layer_mostly_put_away_holds_up_no_other_machines_work_in_the_module`, fails the same way there without this change; it is a timing test, and that server is itself a VM.
- [GitHub Actions](https://github.com/akhilgurrala1-hub/virtax-fold/actions/workflows/fold.yml) runs all of it on x86-64, in VMs that boot Ubuntu's stock kernels: the new tests on 6.17 and 7.0, the rest on 7.0.

## What it costs, and what it does not do

- Finding and folding 1955 MiB read 3360 MiB twice and took 12 s of one processor's work. Looking again when nothing has changed takes about a second of work.
- The first write to a folded page costs about what a machine pays anyway for its first write to a page it shares with its point: 1.0 µs against 1.1 µs here, 3.2 to 3.5 against 3.5 to 3.8 on GitHub's AMD machines. A test holds it to at most twice. A fold takes 1.3 µs a page here and 2.3 to 3.3 there.
- Reading the installed files took 251 s right after folding, against 242 s before (five machines at once, on a server that is itself a VM). Read again, it took 173 s.
- A fold takes the module's global lock, 256 pairs at a time at most.
- It works on 4 KiB pages, on one server. It does not fold into the layers machines already share, or into a layer read from a file.
- With put-away on, it reads pages that were put away back from their file to look at them.
- The last machine to hold a folded page still pays for one copy when it writes to it.
- The memory figures come from one arm64 server that is itself a VM on a laptop. On x86-64 the module's tests have run, but no whole Virtax server with Fold; nothing here has run on bare metal.

## Licences

The module's C and Zig are GPL-2.0-only, as the rest of it. `worker/fold` has the repository's own licence, PolyForm Noncommercial 1.0.0 with the small-company exception. See [LICENSE](LICENSE). Built on [Virtax](https://github.com/boxd-sh/virtax) at `e796f47d`, with the help of an AI coding assistant.
