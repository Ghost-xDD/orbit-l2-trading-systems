/// Best-effort CPU pin. No-op on non-Linux and on failure.

pub fn cpu_count() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
}

pub fn pin_current_cpu(cpu: usize) {
    #[cfg(target_os = "linux")]
    {
        unsafe {
            let mut set = std::mem::zeroed::<libc::cpu_set_t>();
            libc::CPU_ZERO(&mut set);
            libc::CPU_SET(cpu, &mut set);
            let _ = libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set);
        }
    }
    let _ = cpu;
}

pub const HELPER_CPUS: &[usize] = &[3];

pub fn pin_current_cpu_set(cpus: &[usize]) {
    #[cfg(target_os = "linux")]
    {
        unsafe {
            let mut set = std::mem::zeroed::<libc::cpu_set_t>();
            libc::CPU_ZERO(&mut set);
            for &cpu in cpus {
                libc::CPU_SET(cpu, &mut set);
            }
            let _ = libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set);
        }
    }
    let _ = cpus;
}

pub fn pin_helpers() {
    if cpu_count() >= 4 {
        pin_current_cpu_set(HELPER_CPUS);
    }
}

pub fn spawn_helper<F>(name: &'static str, f: F) -> std::thread::JoinHandle<()>
where
    F: FnOnce() + Send + 'static,
{
    std::thread::Builder::new()
        .name(name.to_string())
        .spawn(move || {
            pin_helpers();
            f();
        })
        .expect("spawn helper")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_count_is_at_least_one() {
        assert!(cpu_count() >= 1);
    }

    #[test]
    fn pin_does_not_panic() {
        pin_current_cpu(0);
    }

    #[test]
    fn helper_cpus_is_cpu_three() {
        assert_eq!(HELPER_CPUS, &[3]);
    }

    #[test]
    fn pin_set_does_not_panic() {
        pin_current_cpu_set(HELPER_CPUS);
        pin_current_cpu_set(&[]);
        pin_helpers();
    }

    #[test]
    fn spawn_helper_runs_and_joins() {
        let (tx, rx) = std::sync::mpsc::channel();
        let h = spawn_helper("test-helper", move || {
            tx.send(std::thread::current().name().map(|s| s.to_string()))
                .unwrap();
        });
        let name = rx.recv().unwrap();
        assert_eq!(name.as_deref(), Some("test-helper"));
        h.join().unwrap();
    }
}
