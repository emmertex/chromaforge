//! The memory a large job may hold: one pool for the jobs this app runs, and a ledger of who holds what of it.
//!
//! A budget is sized from what stays put (total memory, a container's limit, a figure the person set). What changes
//! by the second (free memory, memory pressure) can only hold a job back or be reported, never make it bigger.
//!
//! ```text
//! total    = physical memory, or a smaller container limit; unknown: 8 GiB (2 GiB on the web)
//! pool     = 3/4 of total (3/8 on Android)          what the app's caches and jobs may hold together
//! claims   = the cache budget, counted whole, plus every running job's claim
//! grant    = the smallest of: the class's share of total, the pool less the claims (less under trusted pressure),
//!            a container's headroom, and on Linux what is free less a sixteenth of total
//! ```
//!
//! A job that needs no more than 512 MiB (a quarter of a small machine) is admitted whatever the pool holds, except
//! past a container's headroom. A job reserves what it says it needs, not its whole grant. Memory outside this pool
//! (exports, merges, denoise, the Lightroom import) is not counted here.

use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use lcc_sysmem::{Pressure, PressureReading, Trust};
use serde::Serialize;

use crate::refusal::{Advice, Basis, Holder, Refusal};

pub const GIB: u64 = 1 << 30;

/// Assumed where the platform doesn't say how much memory there is.
pub const ASSUMED_TOTAL: u64 = if cfg!(target_arch = "wasm32") { 2 * GIB } else { 8 * GIB };

/// The setting (an environment variable, `<PREFIX>_RENDER_MEMORY`, in GiB) that replaces the grant of a render.
pub const RENDER_MEMORY_ENV: &str = "RENDER_MEMORY";

const MIN_GRANT: u64 = 512 << 20;

/// What kind of job asks. A closed list: each kind has its own share.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum JobClass {
    /// Print, book and contact sheet: every photo's render held until the file is written.
    Render,
}

impl JobClass {
    /// The class named `name` in a command's parameters.
    pub fn parse(name: &str) -> Option<Self> {
        (name == "render").then_some(Self::Render)
    }

    /// The most of `total` one job of this class may be granted.
    fn cap(self, total: u64, android: bool) -> u64 {
        match self {
            Self::Render => total / if android { 4 } else { 2 },
        }
    }
}

/// A container's (cgroup's) memory limit, when it is smaller than the computer's memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Container {
    pub limit: u64,
    /// Room left under the limit now; `None` when the usage can't be read.
    pub headroom: Option<u64>,
}

/// What is known of the computer at one moment. A plain value, so that tests say what machine they are on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MachineMemory {
    pub total: Option<u64>,
    pub pressure: Option<PressureReading>,
    /// `MemAvailable` (Linux and Android).
    pub mem_available: Option<u64>,
    pub container: Option<Container>,
    /// The cache budget, which stands in the pool whether or not the caches are full.
    pub standing: u64,
    pub android: bool,
}

/// The system's memory-pressure reading. When there is none, the safeguard that scales a budget by pressure is off,
/// so say why (once per process, at info level: a desktop without a cgroup pressure file is normal) instead of
/// letting "not measured" pass for "normal".
pub(crate) fn system_pressure() -> Option<lcc_sysmem::PressureReading> {
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    match lcc_sysmem::pressure::try_pressure() {
        Ok(reading) => Some(reading),
        Err(why) => {
            if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
                log::info!("memory pressure is not measured here ({why:?}); jobs are not held back by it");
            }
            None
        }
    }
}

impl MachineMemory {
    /// This computer, now. Reading the cache budget for the first time also sets the caches' limits.
    pub fn here() -> Self {
        Self {
            total: lcc_sysmem::total_memory(),
            pressure: system_pressure(),
            mem_available: lcc_sysmem::mem_available(),
            container: lcc_sysmem::limits::binding_cgroup().map(|(limit, headroom)| Container { limit, headroom }),
            standing: crate::memory::budget() as u64,
            android: cfg!(target_os = "android"),
        }
    }

    pub fn total_or_assumed(&self) -> u64 {
        self.total.unwrap_or(ASSUMED_TOTAL)
    }

    pub fn pool(&self) -> u64 {
        let total = self.total_or_assumed();
        if self.android { total / 8 * 3 } else { total / 4 * 3 }
    }

    /// The pressure that may hold a job back: a reading that isn't trusted only gets reported.
    fn trusted_pressure(&self) -> Pressure {
        match self.pressure {
            Some(PressureReading { level, trust: Trust::Trusted }) => level,
            _ => Pressure::Normal,
        }
    }
}

/// The most a job of `class` may hold now, and why no more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grant {
    pub bytes: u64,
    pub basis: Basis,
}

/// The grant for a job of `class`, while running jobs hold `claimed` bytes; `override_bytes` (a figure the person set)
/// replaces it, whatever the claims, the pressure or a container say.
pub fn grant(class: JobClass, machine: &MachineMemory, claimed: u64, override_bytes: Option<u64>) -> Grant {
    if let Some(bytes) = override_bytes {
        return Grant { bytes, basis: Basis::Override };
    }
    let total = machine.total_or_assumed();
    let room = machine.pool().saturating_sub(machine.standing.saturating_add(claimed));
    let pressure = machine.trusted_pressure();
    let pressed = match pressure {
        Pressure::Normal => room,
        Pressure::Warn => room / 2,
        Pressure::Critical => room / 4,
    };
    let cap = class.cap(total, machine.android);
    let mut grant = Grant { bytes: cap.min(pressed), basis: if machine.total.is_none() { Basis::AssumedTotal } else { Basis::PoolShare } };
    if pressed < cap && pressure != Pressure::Normal {
        grant.basis = Basis::PoolReducedByPressure;
    }
    // room left under a container's limit; where it can't be read, what the caches would leave of the limit
    let headroom = machine.container.map(|c| c.headroom.unwrap_or_else(|| c.limit.saturating_sub(machine.standing)));
    // what is free is only ever a check, and only outside a container (whose own headroom is the bound)
    if machine.container.is_none()
        && let Some(free) = machine.mem_available
    {
        let left = free.saturating_sub(total / 16);
        if left < grant.bytes {
            grant = Grant { bytes: left, basis: Basis::FreeMemoryVeto };
        }
    }
    if let Some(h) = headroom
        && h < grant.bytes
    {
        grant = Grant { bytes: h, basis: Basis::CgroupHeadroom };
    }
    let floor = MIN_GRANT.min(total / 4);
    if grant.bytes < floor {
        // the floor lifts the figure; a reason outside the pool stays, so that a refusal can still give it
        let basis = match grant.basis {
            Basis::PoolShare | Basis::AssumedTotal => Basis::MinimumGrant,
            other => other,
        };
        grant = Grant { bytes: floor, basis };
    }
    // (a container wins over the floor: overcommitting there gets the process killed)
    if let Some(h) = headroom
        && h < grant.bytes
    {
        grant = Grant { bytes: h, basis: Basis::CgroupHeadroom };
    }
    grant
}

#[derive(Debug, Default)]
struct State {
    next: u64,
    claims: Vec<(u64, ClaimRow)>,
    last_refusal: Option<Refusal>,
}

/// One running job's claim, as reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ClaimRow {
    pub class: JobClass,
    pub bytes: u64,
    pub owner: &'static str,
}

/// Who holds what of the pool. The app has one ([`MemoryLedger::global`]); tests make their own.
#[derive(Clone, Debug, Default)]
pub struct MemoryLedger(Arc<Mutex<State>>);

/// Memory reserved for a job, given back when dropped.
#[derive(Debug)]
pub struct Claim {
    ledger: MemoryLedger,
    id: u64,
    /// The grant the claim was admitted under.
    pub grant: u64,
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.ledger.lock().claims.retain(|(id, _)| *id != self.id);
    }
}

impl MemoryLedger {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn global() -> &'static MemoryLedger {
        static LEDGER: OnceLock<MemoryLedger> = OnceLock::new();
        LEDGER.get_or_init(MemoryLedger::new)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Reserve `need` bytes for a job, or say why not. Checking and reserving happen under one lock, so two jobs never
    /// both take the same free memory. It never waits.
    pub fn try_claim(
        &self,
        class: JobClass,
        need: u64,
        owner: &'static str,
        machine: &MachineMemory,
        override_bytes: Option<u64>,
    ) -> Result<Claim, Refusal> {
        let mut state = self.lock();
        let grant = admit(&mut state, class, need, machine, override_bytes)?;
        state.next = state.next.wrapping_add(1);
        let id = state.next;
        state.claims.push((id, ClaimRow { class, bytes: need, owner }));
        Ok(Claim { ledger: self.clone(), id, grant: grant.bytes })
    }

    /// [`Self::try_claim`] for a job that goes faster with more of `extra_each` bytes (one more render at once): `need`
    /// is the least it can run on, and each of up to `extra_max` more is claimed too while half of what the grant
    /// leaves beside `need` has room for it (the extras are held until the job ends, so the other half stays for a
    /// job that starts meanwhile). Returns the claim and how many were taken. Refused only when `need` itself
    /// doesn't fit.
    pub fn try_claim_up_to(
        &self,
        class: JobClass,
        need: u64,
        extra_each: u64,
        extra_max: u64,
        owner: &'static str,
        machine: &MachineMemory,
        override_bytes: Option<u64>,
    ) -> Result<(Claim, u64), Refusal> {
        let mut state = self.lock();
        let grant = admit(&mut state, class, need, machine, override_bytes)?;
        let spare = grant.bytes.saturating_sub(need) / 2;
        let taken = spare.checked_div(extra_each).map_or(extra_max, |room| extra_max.min(room));
        let bytes = need.saturating_add(taken.saturating_mul(extra_each));
        state.next = state.next.wrapping_add(1);
        let id = state.next;
        state.claims.push((id, ClaimRow { class, bytes, owner }));
        Ok((Claim { ledger: self.clone(), id, grant: grant.bytes }, taken))
    }

    /// Whether a claim of `need` would be granted now, reserving nothing: to refuse a job before asking anything
    /// about it.
    pub fn precheck(&self, class: JobClass, need: u64, machine: &MachineMemory, override_bytes: Option<u64>) -> Result<(), Refusal> {
        admit(&mut self.lock(), class, need, machine, override_bytes).map(|_| ())
    }

    /// [`Self::precheck`] as a yes or no that leaves no refusal behind: for weighing another way to run a job.
    pub fn fits(&self, class: JobClass, need: u64, machine: &MachineMemory, override_bytes: Option<u64>) -> bool {
        let claimed = self.lock().claims.iter().fold(0u64, |sum, (_, c)| sum.saturating_add(c.bytes));
        need <= grant(class, machine, claimed, override_bytes).bytes
    }

    pub fn claims(&self) -> Vec<ClaimRow> {
        self.lock().claims.iter().map(|(_, c)| *c).collect()
    }

    pub fn last_refusal(&self) -> Option<Refusal> {
        self.lock().last_refusal.clone()
    }
}

/// The grant for a job needing `need` beside the claims held, or the refusal (which is kept for the report).
fn admit(state: &mut State, class: JobClass, need: u64, machine: &MachineMemory, override_bytes: Option<u64>) -> Result<Grant, Refusal> {
    let claimed = state.claims.iter().fold(0u64, |sum, (_, c)| sum.saturating_add(c.bytes));
    let grant = grant(class, machine, claimed, override_bytes);
    if need > grant.bytes {
        let refusal = refusal(class, need, grant, claimed, machine);
        state.last_refusal = Some(refusal.clone());
        return Err(refusal);
    }
    Ok(grant)
}

fn refusal(class: JobClass, need: u64, grant: Grant, claimed: u64, machine: &MachineMemory) -> Refusal {
    let cap = class.cap(machine.total_or_assumed(), machine.android);
    let room = machine.pool().saturating_sub(machine.standing.saturating_add(claimed));
    // what holds the memory, only where the pool (not a container or free memory) is what fell short: the larger of the
    // running jobs and the caches
    let holder = match grant.basis {
        Basis::PoolReducedByPressure => Some(Holder::Pressure),
        Basis::PoolShare | Basis::AssumedTotal | Basis::MinimumGrant if room < cap => Some(if claimed > 0 && claimed >= machine.standing {
            Holder::Render { bytes: claimed }
        } else {
            Holder::CacheBudget { bytes: machine.standing }
        }),
        _ => None,
    };
    let mut advice = vec![Advice::FewerPhotos, Advice::SmallerOutput];
    if matches!(holder, Some(Holder::CacheBudget { .. })) {
        advice.push(Advice::SmallerCache);
    }
    // (only pressure that is acted on, or free memory running out, is other apps' doing)
    if grant.basis == Basis::FreeMemoryVeto || machine.trusted_pressure() != Pressure::Normal {
        advice.push(Advice::CloseOtherApps);
    }
    advice.push(Advice::RaiseOverride);
    Refusal { needed: need, granted: grant.bytes, basis: grant.basis, holder, advice }
}

/// `bytes` needed, in whole megabytes, rounded up: what is given is rounded down, so a refusal never reads as if the
/// two were the same.
pub fn needed_mb(bytes: u64) -> u64 {
    bytes.div_ceil(1 << 20)
}

/// [`JobBudget::claim`] against this app on this computer: for a job outside the print family that is counted for its
/// own `need` only (a slideshow, a movie, a gallery). `session_override` is the session's figure, if the person set one.
pub fn claim_here(session_override: Option<u64>, need: u64, owner: &'static str) -> Result<Claim, Refusal> {
    JobBudget::here(session_override, None).claim(need, owner)
}

/// What a refusal says to someone reading it: how much `what` needs, what it can have and why, and what to do
/// (`shrink` is the job's own way to need less). A program reads the [`Refusal`] instead.
pub fn refusal_message(what: &str, shrink: &str, refusal: &Refusal) -> String {
    let mb = |bytes: u64| bytes >> 20;
    if refusal.basis == Basis::PressureStop {
        // (stopped part way: `needed` is what the job held, and nothing was written)
        return format!(
            "{what} was stopped because the computer ran critically short of memory (it held about {} MB); nothing was written: \
             close other apps, or {shrink}, and run it again",
            needed_mb(refusal.needed)
        );
    }
    let why = match (refusal.holder, refusal.basis) {
        (Some(Holder::Render { bytes }), _) => format!(", with other jobs holding {} MB", mb(bytes)),
        (Some(Holder::CacheBudget { bytes }), _) => format!(", with the caches set to keep {} MB", mb(bytes)),
        (Some(Holder::Pressure), _) => ", as the system is short of memory".to_string(),
        (None, Basis::CgroupHeadroom) => ", the room left under this container's limit".to_string(),
        (None, Basis::FreeMemoryVeto) => ", as little memory is free".to_string(),
        (None, _) => String::new(),
    };
    let mut close = String::new();
    if refusal.advice.contains(&Advice::SmallerCache) {
        close.push_str("lower the memory for caches (app.memoryBudget), ");
    }
    if refusal.advice.contains(&Advice::CloseOtherApps) {
        close.push_str("close other apps, ");
    }
    format!(
        "{what} needs about {} MB of memory (this computer can give it {} MB{why}): {shrink}, {close}or set {}=<GiB> (or run \
         app.jobMemoryOverride) to allow more",
        needed_mb(refusal.needed),
        mb(refusal.granted),
        lcc_brand::env_var(RENDER_MEMORY_ENV)
    )
}

/// A figure set in GiB, as bytes; `None` for anything but a positive finite number. A huge one is "all of it".
pub fn gib_bytes(gib: f64) -> Option<u64> {
    // (a float to integer conversion saturates)
    (gib.is_finite() && gib > 0.0).then_some((gib * GIB as f64) as u64)
}

/// The figure that replaces a render's grant: the one set in the session, else `<PREFIX>_RENDER_MEMORY`, else
/// `also` (a job's own older variable). One that isn't a positive number is passed over.
pub fn render_override(session: Option<u64>, also: Option<&str>) -> Option<u64> {
    override_from(session, also, lcc_brand::env)
}

fn override_from(session: Option<u64>, also: Option<&str>, env: impl Fn(&str) -> Option<String>) -> Option<u64> {
    let set = |name: &str| env(name).and_then(|v| v.trim().parse::<f64>().ok()).and_then(gib_bytes);
    session.or_else(|| set(RENDER_MEMORY_ENV)).or_else(|| also.and_then(set))
}

/// What a job is admitted against: the ledger, the machine and the person's own figure.
pub struct JobBudget {
    pub ledger: MemoryLedger,
    pub machine: MachineMemory,
    pub override_bytes: Option<u64>,
}

impl JobBudget {
    /// A claim of `need` bytes on behalf of `owner`, held until it is dropped; refused when the grant is smaller.
    pub fn claim(&self, need: u64, owner: &'static str) -> Result<Claim, Refusal> {
        self.ledger.try_claim(JobClass::Render, need, owner, &self.machine, self.override_bytes)
    }

    /// This app on this computer, now; `also` names a job's own older environment variable.
    pub fn here(session_override: Option<u64>, also: Option<&str>) -> Self {
        Self { ledger: MemoryLedger::global().clone(), machine: MachineMemory::here(), override_bytes: render_override(session_override, also) }
    }
}

/// `app.jobMemory`'s reply.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobMemoryReport {
    pub total: u64,
    /// The platform didn't say; `total` is a guess.
    pub total_assumed: bool,
    pub pool: u64,
    /// The cache budget, counted whole.
    pub standing: u64,
    pub claims: Vec<ClaimRow>,
    /// What a render would be granted now.
    pub render_grant: u64,
    pub render_basis: Basis,
    /// The figure set for renders (session or environment).
    pub render_override: Option<u64>,
    pub mem_available: Option<u64>,
    pub container: Option<Container>,
    /// `normal`, `warn` or `critical`, and whether it is acted on.
    pub pressure: Option<(&'static str, bool)>,
    pub last_refusal: Option<Refusal>,
    /// Held by photos exporting side by side: outside the pool.
    pub export_bytes: u64,
}

pub fn report(ledger: &MemoryLedger, machine: &MachineMemory, override_bytes: Option<u64>) -> JobMemoryReport {
    let claims = ledger.claims();
    let claimed = claims.iter().fold(0u64, |sum, c| sum.saturating_add(c.bytes));
    let now = grant(JobClass::Render, machine, claimed, override_bytes);
    JobMemoryReport {
        total: machine.total_or_assumed(),
        total_assumed: machine.total.is_none(),
        pool: machine.pool(),
        standing: machine.standing,
        claims,
        render_grant: now.bytes,
        render_basis: now.basis,
        render_override: override_bytes,
        mem_available: machine.mem_available,
        container: machine.container,
        pressure: machine.pressure.map(|p| {
            let level = match p.level {
                Pressure::Normal => "normal",
                Pressure::Warn => "warn",
                Pressure::Critical => "critical",
            };
            (level, p.trust == Trust::Trusted)
        }),
        last_refusal: ledger.last_refusal(),
        export_bytes: crate::memory::export_gate().usage().0 as u64,
    }
}

#[cfg(test)]
#[path = "tests_job_memory.rs"]
mod tests;
