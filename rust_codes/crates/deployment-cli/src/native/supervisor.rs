//! Signal handling and process group lifetime for a foreground service set.
use crate::config::Result;
use std::{
    os::unix::process::CommandExt,
    process::{Child, Command},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

static STOP: AtomicBool = AtomicBool::new(false);
extern "C" fn stop(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}
fn terminate(children: &mut Vec<Child>) {
    // Ask each application to drain its own workers and leases first. In
    // particular, the WebUI host must cancel EIP operations before its
    // scheduler releases the shared PostgreSQL lease.
    for child in children.iter_mut() {
        if matches!(child.try_wait(), Ok(None)) {
            unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
        }
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        children.retain_mut(|child| {
            let exited = matches!(child.try_wait(), Ok(Some(_)));
            if exited {
                // A failed group leader can leave a renderer or worker behind.
                unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
            }
            !exited
        });
        if children.is_empty() {
            return;
        }
        if Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    for child in children {
        unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
        let _ = child.wait();
    }
}

pub(super) fn run_group(mut commands: Vec<Command>) -> Result<()> {
    if commands.len() == 1 {
        let _ = commands[0].exec();
        return Err(());
    }
    unsafe {
        // The handler only sets an atomic flag. Shutdown and waitpid run on the main thread.
        libc::signal(libc::SIGINT, stop as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, stop as *const () as libc::sighandler_t);
    }
    let mut children = vec![];
    let result = (|| {
        for c in &mut commands {
            children.push(c.process_group(0).spawn().map_err(|_| ())?);
        }
        loop {
            if STOP.load(Ordering::Relaxed) {
                return Ok(());
            }
            for child in &mut children {
                if child.try_wait().map_err(|_| ())?.is_some() {
                    return Err(());
                }
            }
            thread::sleep(Duration::from_millis(100));
        }
    })();
    terminate(&mut children);
    result
}
