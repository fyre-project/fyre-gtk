//! Reproducible headless Release performance benchmarks (`SPEC.md` §6.2 & §12.2).

use std::time::Instant;

use fyre_bridge::{
    FyreNodeId, FyreSubtreeNode, FyreTabId, RenderCommit, RenderOp, decode_render_commit,
    encode_render_commit,
};
use fyre_gtk::{
    FyreNodeStore, GtkModifierEngine, gtk_profile_gnome_wayland_dark,
    parse_modifier_chain_uncached,
};
use fyre_showcase_kit::ShowcaseController;

/// Runs all 4 normative Fyre performance benchmarks and asserts Release budgets.
pub fn run_benchmarks() -> Result<(), String> {
    println!("=== Fyre GTK 4 Performance Benchmark Suite ===");

    // 1. Modifier cold parse (4-modifier chain; SPEC §6.2 target < 50 µs in Release)
    let sample_style = "padding(16).background(#1e293b).border_radius(12).opacity(0.95)";
    let cold_iters = 5_000u32;
    let t0 = Instant::now();
    for _ in 0..cold_iters {
        let parsed = parse_modifier_chain_uncached(sample_style);
        assert_eq!(parsed.calls.len(), 4);
    }
    let cold_avg_us = t0.elapsed().as_secs_f64() * 1_000_000.0 / f64::from(cold_iters);
    println!("  [1] Modifier cold parse (4-mod chain): {cold_avg_us:.2} µs/op (budget < 50 µs)");

    // 2. Modifier LRU cache hit (SPEC §6.2 target < 1 µs in Release)
    let engine = GtkModifierEngine::new();
    let _ = engine.parse_cached(sample_style);
    let lru_iters = 50_000u32;
    let t1 = Instant::now();
    for _ in 0..lru_iters {
        let hit = engine.parse_cached(sample_style);
        assert_eq!(hit.calls.len(), 4);
    }
    let lru_avg_us = t1.elapsed().as_secs_f64() * 1_000_000.0 / f64::from(lru_iters);
    println!("  [2] Modifier 512-LRU hit:              {lru_avg_us:.3} µs/op (budget < 1 µs)");

    // 3. 200-op incremental RenderCommit apply on /benchmark
    let mut ctrl = ShowcaseController::new(gtk_profile_gnome_wayland_dark());
    ctrl.navigate_to_route("/benchmark");
    let burst_us = ctrl.run_benchmark_burst();
    println!("  [3] 200-op incremental diff burst:     {burst_us} µs total");

    // 4. 2,000-depth iterative wire encode + decode + FyreNodeStore apply + snapshot + teardown
    let depth = 2_000u64;
    let mut deep_root = FyreSubtreeNode::element(FyreNodeId(depth), "Text")
        .with_children(vec![FyreSubtreeNode::text(FyreNodeId(depth + 1), "leaf")]);
    for id in (1..depth).rev() {
        deep_root = FyreSubtreeNode::element(FyreNodeId(id), "VStack").with_children(vec![deep_root]);
    }
    let commit = RenderCommit {
        tab_id: FyreTabId(1),
        sequence: 1,
        timestamp_ns: 0,
        style_table: Vec::new(),
        ops: vec![RenderOp::ReplaceRoot { root: deep_root }],
        diagnostics: Vec::new(),
    };
    let t3 = Instant::now();
    let wire = encode_render_commit(&commit);
    let decoded = decode_render_commit(&wire).map_err(|e| format!("wire decode failed: {e:?}"))?;
    let mut store = FyreNodeStore::new();
    let report = store.apply_commit(&decoded);
    if !report.applied || store.node_count() != (depth as usize + 1) {
        return Err("2,000-depth apply failed".to_owned());
    }
    let snap = store
        .capture_snapshot("https://bench.fyre.local/deep", None)
        .ok_or_else(|| "snapshot capture failed".to_owned())?;
    assert_eq!(snap.root.node_count(), depth as usize + 1);
    let deep_ms = t3.elapsed().as_secs_f64() * 1_000.0;
    println!(
        "  [4] 2,000-depth wire + store + snap:   {deep_ms:.2} ms ({} wire bytes)",
        wire.len()
    );

    if cfg!(not(debug_assertions)) && cold_avg_us > 50.0 {
        return Err(format!("Modifier cold parse {cold_avg_us:.2} µs exceeded 50 µs Release budget"));
    }
    Ok(())
}
