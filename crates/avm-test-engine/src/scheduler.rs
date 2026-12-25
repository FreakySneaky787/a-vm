// SPDX-License-Identifier: Apache-2.0

//! Whether a target job may start under the ceilings (ADR-0025). The
//! controller keeps the queue (FIFO) and asks [`fits`] for its head.

use avm_domain::format_size;
use avm_domain::run::Ceilings;

/// What one target job's VM takes while it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Need {
    pub vcpus: u32,
    pub ram_bytes: u64,
}

/// What runs now: the scheduler's jobs and every other active VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InUse {
    /// Target jobs started by the scheduler.
    pub jobs: u32,
    pub vcpus: u32,
    pub ram_bytes: u64,
}

/// The answer for one job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fit {
    Now,
    /// It fits once something ends; why it waits.
    Wait(String),
    /// It can never fit under these ceilings.
    Never(String),
}

/// Whether a job may start now. `free_disk` is the free space of the data
/// directory's volume; it is checked against `min_free_disk` before every
/// start, because each VM's overlay grows.
pub fn fits(need: Need, in_use: InUse, c: &Ceilings, free_disk: u64) -> Fit {
    if need.vcpus > c.max_vcpus {
        return Fit::Never(format!(
            "its VM has {} vCPUs, more than max_vcpus ({})",
            need.vcpus, c.max_vcpus
        ));
    }
    if need.ram_bytes > c.max_guest_ram {
        return Fit::Never(format!(
            "its VM has {} of memory, more than max_guest_ram ({})",
            format_size(need.ram_bytes),
            format_size(c.max_guest_ram)
        ));
    }
    if in_use.jobs >= c.max_concurrent_runs {
        return Fit::Wait(format!(
            "waiting: {} test target(s) running, max_concurrent_runs is {}",
            in_use.jobs, c.max_concurrent_runs
        ));
    }
    // A job on a VM that already runs (persistent mode) adds no vCPUs and no
    // memory: the VM is counted in `in_use` already. It must not wait for
    // VMs that are over the ceilings on their own, its own VM among them.
    if need.vcpus > 0 && in_use.vcpus.saturating_add(need.vcpus) > c.max_vcpus {
        return Fit::Wait(format!(
            "waiting for vCPUs: {} of max_vcpus {} in use, this target needs {}",
            in_use.vcpus, c.max_vcpus, need.vcpus
        ));
    }
    if need.ram_bytes > 0 && in_use.ram_bytes.saturating_add(need.ram_bytes) > c.max_guest_ram {
        return Fit::Wait(format!(
            "waiting for memory: {} of max_guest_ram {} in use, this target needs {}",
            format_size(in_use.ram_bytes),
            format_size(c.max_guest_ram),
            format_size(need.ram_bytes)
        ));
    }
    if free_disk < c.min_free_disk {
        return Fit::Wait(format!(
            "waiting for disk space: {} free, min_free_disk is {}",
            format_size(free_disk),
            format_size(c.min_free_disk)
        ));
    }
    Fit::Now
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    fn ceilings() -> Ceilings {
        Ceilings {
            max_concurrent_runs: 2,
            max_vcpus: 8,
            max_guest_ram: 16 * GIB,
            min_free_disk: 10 * GIB,
            max_artifact_bytes: GIB,
            keep_runs: 0,
        }
    }

    fn need(vcpus: u32, ram: u64) -> Need {
        Need {
            vcpus,
            ram_bytes: ram * GIB,
        }
    }

    fn used(jobs: u32, vcpus: u32, ram: u64) -> InUse {
        InUse {
            jobs,
            vcpus,
            ram_bytes: ram * GIB,
        }
    }

    #[test]
    fn a_job_on_a_running_vm_does_not_wait_for_vcpus_or_memory() {
        let c = ceilings();
        // The user's VMs alone are over both ceilings.
        let over = used(0, c.max_vcpus + 1, (c.max_guest_ram >> 30) + 1);
        assert_eq!(fits(Need::default(), over, &c, 100 * GIB), Fit::Now);
        // The other ceilings still hold.
        assert!(matches!(
            fits(
                Need::default(),
                used(c.max_concurrent_runs, 0, 0),
                &c,
                100 * GIB
            ),
            Fit::Wait(_)
        ));
        assert!(matches!(fits(Need::default(), over, &c, 0), Fit::Wait(_)));
    }

    #[test]
    fn each_ceiling_decides() {
        let c = ceilings();
        let disk = 100 * GIB;
        assert_eq!(fits(need(2, 4), used(0, 0, 0), &c, disk), Fit::Now);
        assert_eq!(fits(need(2, 4), used(1, 6, 12), &c, disk), Fit::Now);
        let wait = |f: Fit, what: &str| match f {
            Fit::Wait(why) => assert!(why.contains(what), "{why}"),
            other => panic!("{other:?}"),
        };
        wait(
            fits(need(2, 4), used(2, 0, 0), &c, disk),
            "max_concurrent_runs",
        );
        wait(fits(need(4, 4), used(1, 6, 0), &c, disk), "vCPUs");
        wait(fits(need(2, 8), used(1, 0, 12), &c, disk), "memory");
        wait(fits(need(2, 4), used(0, 0, 0), &c, 9 * GIB), "disk space");
        let never = |f: Fit, what: &str| match f {
            Fit::Never(why) => assert!(why.contains(what), "{why}"),
            other => panic!("{other:?}"),
        };
        never(fits(need(9, 1), used(0, 0, 0), &c, disk), "max_vcpus (8)");
        never(fits(need(1, 17), used(2, 8, 16), &c, disk), "max_guest_ram");
    }
}
