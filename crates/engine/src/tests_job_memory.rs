use super::*;

const MIB: u64 = 1 << 20;

/// A desktop with `gib` of memory and the automatic cache budget (a quarter, at most 16 GiB).
fn desktop(gib: u64) -> MachineMemory {
    MachineMemory { total: Some(gib * GIB), standing: (gib / 4).min(16) * GIB, ..Default::default() }
}

fn pressed(mut m: MachineMemory, level: Pressure, trust: Trust) -> MachineMemory {
    m.pressure = Some(PressureReading { level, trust });
    m
}

fn render(m: &MachineMemory, claimed: u64) -> (u64, Basis) {
    let g = grant(JobClass::Render, m, claimed, None);
    (g.bytes, g.basis)
}

#[test]
fn the_grant_is_half_of_memory_within_what_the_pool_has_left() {
    assert_eq!(render(&desktop(16), 0), (8 * GIB, Basis::PoolShare));
    assert_eq!(render(&desktop(128), 0), (64 * GIB, Basis::PoolShare));
    assert_eq!(render(&desktop(8), 0), (4 * GIB, Basis::PoolShare));
    // pool 12, cache 4: a render holding 3 leaves 5
    assert_eq!(render(&desktop(16), 3 * GIB), (5 * GIB, Basis::PoolShare));
    assert_eq!(render(&desktop(16), 8 * GIB), (512 * MIB, Basis::MinimumGrant));
    assert_eq!(render(&desktop(16), u64::MAX), (512 * MIB, Basis::MinimumGrant), "no overflow");
    let unknown = MachineMemory { standing: 3 * GIB / 2, ..Default::default() };
    assert_eq!((unknown.pool(), render(&unknown, 0)), (6 * GIB, (4 * GIB, Basis::AssumedTotal)));
}

#[test]
fn only_trusted_pressure_shrinks_a_grant() {
    let m = desktop(16);
    assert_eq!(render(&pressed(m, Pressure::Normal, Trust::Trusted), 0), (8 * GIB, Basis::PoolShare));
    assert_eq!(render(&pressed(m, Pressure::Warn, Trust::Trusted), 0), (4 * GIB, Basis::PoolReducedByPressure));
    assert_eq!(render(&pressed(m, Pressure::Critical, Trust::Trusted), 0), (2 * GIB, Basis::PoolReducedByPressure));
    assert_eq!(render(&pressed(desktop(128), Pressure::Critical, Trust::Trusted), 0), (20 * GIB, Basis::PoolReducedByPressure));
    for level in [Pressure::Warn, Pressure::Critical] {
        assert_eq!(render(&pressed(m, level, Trust::Advisory), 0), (8 * GIB, Basis::PoolShare), "{level:?}");
    }
}

#[test]
fn android_has_half_the_pool_and_half_the_share() {
    let phone = MachineMemory { total: Some(8 * GIB), standing: GIB, android: true, ..Default::default() };
    assert_eq!((phone.pool(), render(&phone, 0)), (3 * GIB, (2 * GIB, Basis::PoolShare)));
}

#[test]
fn free_memory_only_takes_away_and_only_outside_a_container() {
    let mut m = desktop(32);
    m.mem_available = Some(4 * GIB);
    assert_eq!(render(&m, 0), (2 * GIB, Basis::FreeMemoryVeto), "less a sixteenth");
    m.mem_available = Some(64 * GIB);
    assert_eq!(render(&m, 0), (16 * GIB, Basis::PoolShare), "never raises");
    m.mem_available = Some(GIB);
    assert_eq!(render(&m, 0), (512 * MIB, Basis::FreeMemoryVeto), "saturates at nothing; the floor lifts it, the reason stays");
    m.mem_available = Some(0);
    m.container = Some(Container { limit: 16 * GIB, headroom: Some(12 * GIB) });
    assert_eq!(render(&m, 0).0, 12 * GIB, "a container's own headroom is the bound there");
}

#[test]
fn a_containers_headroom_wins_even_over_the_floor() {
    let inside =
        |headroom| MachineMemory { total: Some(GIB), standing: 256 * MIB, container: Some(Container { limit: GIB, headroom }), ..Default::default() };
    assert_eq!(render(&inside(Some(600 * MIB)), 0), (512 * MIB, Basis::PoolShare));
    assert_eq!(render(&inside(Some(200 * MIB)), 0), (200 * MIB, Basis::CgroupHeadroom));
    assert_eq!(render(&inside(Some(0)), 0), (0, Basis::CgroupHeadroom));
    // usage unreadable: the limit less the caches
    assert_eq!(render(&inside(None), 0).0, 512 * MIB);
    assert_eq!(render(&inside(None), 512 * MIB).0, 256 * MIB, "a small machine's floor is a quarter of it");
}

#[test]
fn a_set_figure_replaces_the_grant_whatever_else_says() {
    let mut m = pressed(desktop(16), Pressure::Critical, Trust::Trusted);
    m.container = Some(Container { limit: GIB, headroom: Some(0) });
    for bytes in [1, 64 * GIB] {
        assert_eq!(grant(JobClass::Render, &m, u64::MAX, Some(bytes)), Grant { bytes, basis: Basis::Override });
    }
    assert_eq!(gib_bytes(0.5), Some(512 * MIB));
    assert_eq!(gib_bytes(1e300), Some(u64::MAX));
    for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert_eq!(gib_bytes(bad), None, "{bad}");
    }
    assert_eq!(render_override(Some(7), None), Some(7), "the session's figure comes first");
}

#[test]
fn a_claim_is_held_until_dropped() {
    let ledger = MemoryLedger::new();
    let m = desktop(16);
    let claim = ledger.try_claim(JobClass::Render, 8 * GIB, "first", &m, None).unwrap();
    assert_eq!(claim.grant, 8 * GIB);
    assert_eq!(ledger.claims(), [ClaimRow { class: JobClass::Render, bytes: 8 * GIB, owner: "first" }]);
    // the pool is full: a small job still runs, a larger one is told what holds the memory
    let small = ledger.try_claim(JobClass::Render, 512 * MIB, "small", &m, None).unwrap();
    let no = ledger.try_claim(JobClass::Render, 512 * MIB + 1, "second", &m, None).unwrap_err();
    assert_eq!((no.needed, no.granted, no.basis), (512 * MIB + 1, 512 * MIB, Basis::MinimumGrant));
    assert_eq!(no.holder, Some(Holder::Render { bytes: 8 * GIB + 512 * MIB }));
    assert_eq!(no.advice, [Advice::FewerPhotos, Advice::SmallerOutput, Advice::RaiseOverride]);
    assert_eq!(ledger.last_refusal(), Some(no));
    drop(claim);
    drop(small);
    assert!(ledger.claims().is_empty());
    assert!(ledger.try_claim(JobClass::Render, 8 * GIB, "third", &m, None).is_ok(), "at the grant");
    assert!(ledger.try_claim(JobClass::Render, 8 * GIB + 1, "fourth", &m, None).is_err(), "one past it");
}

#[test]
fn a_claim_reserves_what_is_needed_not_the_whole_grant() {
    let ledger = MemoryLedger::new();
    let m = desktop(16);
    let sheet = ledger.try_claim(JobClass::Render, 40 * MIB, "sheet", &m, None).unwrap();
    assert!(ledger.try_claim(JobClass::Render, 600 * MIB, "print", &m, None).is_ok());
    drop(sheet);
}

#[test]
fn a_claim_is_given_back_when_its_job_panics() {
    let ledger = MemoryLedger::new();
    let claim = ledger.try_claim(JobClass::Render, GIB, "job", &desktop(16), None).unwrap();
    let ended = std::thread::spawn(move || {
        let _held = claim;
        panic!("the job failed");
    })
    .join();
    assert!(ended.is_err());
    assert!(ledger.claims().is_empty());
}

#[test]
fn close_other_apps_is_advised_only_when_they_are_the_reason() {
    let ledger = MemoryLedger::new();
    let advised = |m: MachineMemory| {
        let no = ledger.try_claim(JobClass::Render, 100 * GIB, "job", &m, None).unwrap_err();
        (no.advice.contains(&Advice::CloseOtherApps), no.advice.contains(&Advice::SmallerCache), no.holder)
    };
    let m = desktop(16);
    assert_eq!(advised(m), (false, false, None), "the class's own share is what is short");
    assert_eq!(advised(pressed(m, Pressure::Warn, Trust::Advisory)), (false, false, None), "a reading only reported");
    assert_eq!(advised(pressed(m, Pressure::Warn, Trust::Trusted)), (true, false, Some(Holder::Pressure)));
    let mut free = m;
    free.mem_available = Some(2 * GIB);
    assert_eq!(advised(free), (true, false, None));
    free.mem_available = Some(GIB + GIB / 4);
    assert_eq!(advised(free), (true, false, None), "also when the floor lifts the figure");
    let mut cache = m;
    cache.standing = 8 * GIB;
    assert_eq!(advised(cache), (false, true, Some(Holder::CacheBudget { bytes: 8 * GIB })));
}

#[test]
fn the_larger_holder_is_named() {
    // caches set to fill the pool: a small job elsewhere is not what holds the memory
    let ledger = MemoryLedger::new();
    let mut m = desktop(64);
    m.standing = 48 * GIB;
    let _small = ledger.try_claim(JobClass::Render, 40 * MIB, "sheet", &m, None).unwrap();
    let no = ledger.try_claim(JobClass::Render, GIB, "job", &m, None).unwrap_err();
    assert_eq!(no.holder, Some(Holder::CacheBudget { bytes: 48 * GIB }));
    let text = refusal_message("this sheet", "select fewer photos", &no);
    assert!(text.contains("memory for caches") && !text.contains("other apps"), "{text}");
}

#[test]
fn a_set_figure_comes_from_the_session_then_the_render_variable_then_the_jobs_own() {
    let env = |name: &str| match name {
        "RENDER_MEMORY" => Some("2".to_string()),
        "OWN" => Some("3".to_string()),
        "BAD" => Some("lots".to_string()),
        _ => None,
    };
    assert_eq!(override_from(Some(7), Some("OWN"), env), Some(7));
    assert_eq!(override_from(None, Some("OWN"), env), Some(2 * GIB));
    assert_eq!(override_from(None, Some("OWN"), |n| (n == "OWN").then(|| "3".to_string())), Some(3 * GIB));
    assert_eq!(override_from(None, None, |n| (n == "OWN").then(|| "3".to_string())), None);
    assert_eq!(override_from(None, Some("BAD"), |n| env(n).filter(|_| n == "BAD")), None);
}

#[test]
fn the_override_command_sets_clears_and_refuses_bad_figures() {
    let mut s = crate::Session::new();
    let set = |s: &mut crate::Session, p: serde_json::Value| s.execute("app.jobMemoryOverride", &p);
    let r = set(&mut s, serde_json::json!({"class": "render", "gib": 0.5})).unwrap();
    assert_eq!((s.job_memory_override, r["renderOverride"].as_u64()), (Some(512 * MIB), Some(512 * MIB)));
    assert_eq!((r["renderGrant"].as_u64(), r["renderBasis"].as_str()), (Some(512 * MIB), Some("override")));
    for bad in [
        serde_json::json!({"class": "render", "gib": 0}),
        serde_json::json!({"class": "render", "gib": -1}),
        serde_json::json!({"class": "render", "gib": "4"}),
        serde_json::json!({"class": "render"}),
        serde_json::json!({"class": "import", "gib": 1}),
        serde_json::json!({"gib": 1}),
    ] {
        assert!(set(&mut s, bad.clone()).is_err(), "{bad}");
        assert_eq!(s.job_memory_override, Some(512 * MIB), "{bad} changes nothing");
    }
    set(&mut s, serde_json::json!({"class": "render", "gib": null})).unwrap();
    assert_eq!(s.job_memory_override, None);

    let report = s.execute("app.jobMemory", &serde_json::json!({})).unwrap();
    for key in ["total", "pool", "standing", "claims", "renderGrant", "renderBasis", "lastRefusal", "exportBytes"] {
        assert!(report.get(key).is_some(), "{key}: {report}");
    }
    assert!(s.execute("library.memory", &serde_json::json!({})).unwrap()["jobs"]["pool"].as_u64().is_some_and(|b| b > 0));
}

#[test]
fn a_need_one_byte_over_reads_as_more_than_what_is_given() {
    assert_eq!([0, 1, MIB, MIB + 1].map(needed_mb), [0, 1, 1, 2]);
    let ledger = MemoryLedger::new();
    let no = ledger.try_claim(JobClass::Render, 512 * MIB + 1, "job", &desktop(16), Some(512 * MIB)).unwrap_err();
    let text = refusal_message("this sheet", "select fewer photos", &no);
    assert!(text.contains("about 513 MB") && text.contains("give it 512 MB"), "{text}");
}

/// More renders at once are claimed only while half of what the grant leaves has room for each: at, one below and one
/// above every step.
#[test]
fn a_job_takes_as_many_extra_renders_as_half_the_grants_room_has_room_for() {
    let machine = desktop(16);
    let (need, each, most) = (1000u64, 300u64, 3u64);
    let ask = |grant: u64, each: u64, most: u64| {
        let ledger = MemoryLedger::new();
        let r = ledger.try_claim_up_to(JobClass::Render, need, each, most, "t", &machine, Some(grant));
        // (the claim is still held while the ledger is read)
        r.map(|(_claim, taken)| (taken, ledger.claims()[0].bytes)).map_err(|_| ())
    };
    // the room beside `need` for `n` extras, counting the half that is left alone
    let room = |n: u64| need + 2 * n * each;
    assert_eq!(ask(need - 1, each, most), Err(()), "not even the least");
    assert_eq!(ask(need, each, most), Ok((0, need)), "the least, and no more");
    assert_eq!(ask(room(1) - 1, each, most), Ok((0, need)), "one byte short of one more");
    assert_eq!(ask(room(1), each, most), Ok((1, need + each)));
    assert_eq!(ask(room(2) - 1, each, most), Ok((1, need + each)));
    assert_eq!(ask(room(3), each, most), Ok((3, need + 3 * each)), "all it wanted");
    assert_eq!(ask(room(3) + 1, each, most), Ok((3, need + 3 * each)), "never more than it wanted");
    assert_eq!(ask(u64::MAX, each, most), Ok((3, need + 3 * each)));
    assert_eq!(ask(need, each, 0), Ok((0, need)), "nothing more wanted");
    assert_eq!(ask(u64::MAX, 0, most), Ok((3, need)), "extras that cost nothing are all taken");
    assert_eq!(ask(u64::MAX, 1, u64::MAX), Ok(((u64::MAX - need) / 2, need + (u64::MAX - need) / 2)), "no overflow");
}

/// A job that took extra renders leaves half of what was spare to the next one.
#[test]
fn a_job_with_extra_renders_leaves_room_for_the_next_job() {
    let machine = desktop(16);
    let ledger = MemoryLedger::new();
    let before = grant(JobClass::Render, &machine, 0, None).bytes;
    let need = before / 10;
    let (_first, taken) = ledger.try_claim_up_to(JobClass::Render, need, 1, u64::MAX, "first", &machine, None).unwrap();
    assert_eq!(taken, (before - need) / 2, "it took as many as it could, which is half");
    let second = (before - need) / 2;
    assert!(ledger.try_claim(JobClass::Render, second, "second", &machine, None).is_ok(), "the other half is there");
    assert!(ledger.try_claim(JobClass::Render, before, "third", &machine, None).is_err(), "and no more than that");
}
