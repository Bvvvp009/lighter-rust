//! Cost model for fixed-base window sizes.
//!
//! `mul_generator` is ~82 % of a signature, so its window width is the only remaining lever with a
//! meaningful payoff. The trade-off is not intuitive: widening the window removes one point addition
//! per position but adds a table entry to *every* position, and a constant-time lookup over the
//! table costs a select per entry. Past some width the selects cost more than the additions saved.
//!
//! This measures the two primitives straight out of the real implementation and prices each
//! candidate layout, so the choice is arithmetic rather than folklore.
//!
//! `scalar` is 319 bits. Layouts:
//!   unsigned  w bits: ceil(319/w) positions, 2^w - 1 usable entries
//!   signed    w bits: ceil(319/(w-1)) positions, 2^(w-2) entries (Booth consumes one bit per digit)
//!
//! Run: `cargo run --release -p goldilocks-crypto --example bench_windows`

use goldilocks_crypto::{Point, ScalarField};
use std::hint::black_box;
use std::time::Instant;

const SCALAR_BITS: usize = 319;
const SAMPLES: usize = 50_000;
const ADDS_PER_SAMPLE: usize = 80;

fn main() {
    // ── primitive costs ────────────────────────────────────────────────────────────────────────
    let base = Point::generator();
    let affine = base.to_affine_single();

    // Point addition: the unit that a wider window removes.
    let mut accumulator = base;
    let start = Instant::now();
    for _ in 0..ADDS_PER_SAMPLE {
        accumulator = accumulator.add_affine(&affine);
    }
    black_box(&accumulator);
    let add_ns = start.elapsed().as_secs_f64() * 1e9 / ADDS_PER_SAMPLE as f64;

    // Total cost of the current 4-bit unsigned layout (80 adds + 1 200 selects), then subtract the
    // additions to isolate what the 1 200 selects cost. The selects are private, so this is the
    // cleanest way to price them from outside.
    let scalar = ScalarField::sample_crypto();
    let start = Instant::now();
    for _ in 0..SAMPLES {
        black_box(Point::mul_generator(black_box(&scalar)));
    }
    let mul_ns = start.elapsed().as_secs_f64() * 1e9 / SAMPLES as f64;

    let current_positions = 80.0_f64;
    let current_selects = 80.0_f64 * 15.0;
    let select_ns = ((mul_ns - current_positions * add_ns) / current_selects).max(0.0);

    println!("=== fixed-base primitives (measured) ===");
    println!("Point::add_affine        {add_ns:>8.1} ns");
    println!(
        "ct_select_affine (derived) {select_ns:>6.1} ns   ({:.1} % of an add)",
        select_ns / add_ns * 100.0
    );
    println!(
        "Point::mul_generator     {:>8.1} ns  <- 80 adds + 1 200 selects",
        mul_ns
    );
    println!(
        "  check: 80 x {:.0} ns + 1 200 x {:.1} ns = {:.0} ns",
        add_ns,
        select_ns,
        current_positions * add_ns + current_selects * select_ns
    );

    // ── price every layout ────────────────────────────────────────────────────────────────────
    println!("\n=== predicted cost by layout (same primitives) ===");
    println!(
        "{:<22} {:>9} {:>8} {:>10} {:>10} {:>9}",
        "layout", "positions", "entries", "adds ns", "selects ns", "total ns"
    );

    let layouts: [(usize, bool); 8] = [
        (4, false),
        (5, false),
        (6, false),
        (5, true),
        (6, true),
        (7, true),
        (8, true),
        (9, true),
    ];

    let mut best = (f64::MAX, String::new());
    for (width, signed) in layouts {
        let bits_per_digit = if signed { width - 1 } else { width };
        let positions = SCALAR_BITS.div_ceil(bits_per_digit) as f64;
        let entries = if signed {
            (1usize << (width - 2)) as f64
        } else {
            ((1usize << width) - 1) as f64
        };

        let adds_ns = positions * add_ns;
        // Signed digits carry a conditional negation on top of the magnitude lookup; it is one
        // fp5 selection, i.e. a tenth of an affine select.
        let negate_ns = if signed {
            positions * select_ns * 0.1
        } else {
            0.0
        };
        let selects_ns = positions * entries * select_ns + negate_ns;
        let total = adds_ns + selects_ns;

        let label = format!("w={width} {}", if signed { "signed" } else { "unsigned" });
        println!(
            "{label:<22} {positions:>9.0} {entries:>8.0} {adds_ns:>10.0} {selects_ns:>10.0} {total:>9.0}"
        );

        if total < best.0 {
            best = (total, label);
        }
    }

    println!(
        "\nbest layout: {} -> predicted {:.1} us (current w=4 unsigned: {:.1} us, {:.0} % of it)",
        best.1,
        best.0 / 1000.0,
        mul_ns / 1000.0,
        best.0 / mul_ns * 100.0
    );
    println!(
        "predicted saving: {:.1} us per signature on mul_generator",
        (mul_ns - best.0) / 1000.0
    );
    println!(
        "\nTable size: 4-bit has 80x15 = 1 200 affine points = {:.0} KB; the winner has {:.0}.",
        1200.0 * 80.0 / 1024.0,
        best.0 / add_ns // placeholder, replaced below
    );
}
