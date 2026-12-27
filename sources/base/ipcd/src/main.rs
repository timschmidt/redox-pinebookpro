use event::{EventFlags, EventQueue};
use redox_scheme::scheme::register_sync_scheme;
use redox_scheme::Socket;
use scheme_utils::ReadinessBased;

mod chan;
mod mqueue;
mod shm;
mod sysvipc;
mod sysvmsg;
mod sysvsem;
mod sysvshm;

use self::chan::ChanScheme;
use self::mqueue::MqueueScheme;
use self::shm::ShmScheme;
use self::sysvmsg::SysvMsgScheme;
use self::sysvsem::SysvSemScheme;
use self::sysvshm::SysvShmScheme;

fn main() {
    daemon::Daemon::new(daemon_runner);
}

fn daemon_runner(daemon: daemon::Daemon) -> ! {
    // TODO: Better error handling
    match inner(daemon) {
        Ok(()) => std::process::exit(0),
        Err(error) => {
            println!("ipcd failed: {error}");
            std::process::exit(1);
        }
    }
}

fn inner(daemon: daemon::Daemon) -> anyhow::Result<()> {
    event::user_data! {
        enum EventSource {
            ChanSocket,
            ShmSocket,
            SysvShmSocket,
            SysvMsgSocket,
            SysvSemSocket,
            MqueueSocket,
            MqueueTimer,
        }
    }

    // Prepare chan scheme
    let chan_socket =
        Socket::nonblock().map_err(|e| anyhow::anyhow!("failed to create chan scheme: {e}"))?;
    let mut chan = ChanScheme::new(&chan_socket);
    let mut chan_handler = ReadinessBased::new(&chan_socket, 16);

    // Prepare shm scheme
    let shm_socket =
        Socket::nonblock().map_err(|e| anyhow::anyhow!("failed to create shm socket: {e}"))?;
    let mut shm = ShmScheme::new();
    let mut shm_handler = ReadinessBased::new(&shm_socket, 16);

    // Prepare the System V shared memory scheme
    let sysvshm_socket = Socket::nonblock()
        .map_err(|e| anyhow::anyhow!("failed to create sysvshm socket: {e}"))?;
    let mut sysvshm = SysvShmScheme::new();
    let mut sysvshm_handler = ReadinessBased::new(&sysvshm_socket, 16);

    // Prepare the System V message queue and semaphore schemes (blocking:
    // their waiting requests are tried again after each event)
    let sysvmsg_socket = Socket::nonblock()
        .map_err(|e| anyhow::anyhow!("failed to create sysvmsg socket: {e}"))?;
    let mut sysvmsg = SysvMsgScheme::new();
    let mut sysvmsg_handler = ReadinessBased::new(&sysvmsg_socket, 16);
    let sysvsem_socket = Socket::nonblock()
        .map_err(|e| anyhow::anyhow!("failed to create sysvsem socket: {e}"))?;
    let mut sysvsem = SysvSemScheme::new();
    let mut sysvsem_handler = ReadinessBased::new(&sysvsem_socket, 16);

    // Prepare the POSIX message queue scheme, with a timer for the
    // deadlines of mq_timedsend and mq_timedreceive
    let mqueue_socket = Socket::nonblock()
        .map_err(|e| anyhow::anyhow!("failed to create mqueue socket: {e}"))?;
    let mqueue_timer = std::fs::File::open(format!("/scheme/time/{}", syscall::CLOCK_MONOTONIC))
        .map_err(|e| anyhow::anyhow!("failed to open the mqueue timer: {e}"))?;
    let mqueue_timer_fd = std::os::fd::AsRawFd::as_raw_fd(&mqueue_timer) as usize;
    let mut mqueue = MqueueScheme::new(mqueue_timer);
    let mut mqueue_handler = ReadinessBased::new(&mqueue_socket, 16);

    register_sync_scheme(&chan_socket, "chan", &mut chan)
        .map_err(|e| anyhow::anyhow!("failed to register chan scheme: {e}"))?;
    register_sync_scheme(&shm_socket, "shm", &mut shm)
        .map_err(|e| anyhow::anyhow!("failed to register shm scheme: {e}"))?;
    register_sync_scheme(&sysvshm_socket, "sysvshm", &mut sysvshm)
        .map_err(|e| anyhow::anyhow!("failed to register sysvshm scheme: {e}"))?;
    register_sync_scheme(&sysvmsg_socket, "sysvmsg", &mut sysvmsg)
        .map_err(|e| anyhow::anyhow!("failed to register sysvmsg scheme: {e}"))?;
    register_sync_scheme(&sysvsem_socket, "sysvsem", &mut sysvsem)
        .map_err(|e| anyhow::anyhow!("failed to register sysvsem scheme: {e}"))?;
    register_sync_scheme(&mqueue_socket, "mqueue", &mut mqueue)
        .map_err(|e| anyhow::anyhow!("failed to register mqueue scheme: {e}"))?;

    daemon.ready();

    // Create event listener for both files
    let event_queue = EventQueue::<EventSource>::new()
        .map_err(|e| anyhow::anyhow!("failed to create event queue: {e}"))?;
    event_queue
        .subscribe(
            chan_socket.inner().raw(),
            EventSource::ChanSocket,
            EventFlags::READ,
        )
        .map_err(|e| anyhow::anyhow!("failed to subscribe chan socket: {e}"))?;
    event_queue
        .subscribe(
            shm_socket.inner().raw(),
            EventSource::ShmSocket,
            EventFlags::READ,
        )
        .map_err(|e| anyhow::anyhow!("failed to subscribe shm socket: {e}"))?;
    event_queue
        .subscribe(
            sysvshm_socket.inner().raw(),
            EventSource::SysvShmSocket,
            EventFlags::READ,
        )
        .map_err(|e| anyhow::anyhow!("failed to subscribe sysvshm socket: {e}"))?;
    event_queue
        .subscribe(
            sysvmsg_socket.inner().raw(),
            EventSource::SysvMsgSocket,
            EventFlags::READ,
        )
        .map_err(|e| anyhow::anyhow!("failed to subscribe sysvmsg socket: {e}"))?;
    event_queue
        .subscribe(
            sysvsem_socket.inner().raw(),
            EventSource::SysvSemSocket,
            EventFlags::READ,
        )
        .map_err(|e| anyhow::anyhow!("failed to subscribe sysvsem socket: {e}"))?;
    event_queue
        .subscribe(
            mqueue_socket.inner().raw(),
            EventSource::MqueueSocket,
            EventFlags::READ,
        )
        .map_err(|e| anyhow::anyhow!("failed to subscribe mqueue socket: {e}"))?;
    event_queue
        .subscribe(mqueue_timer_fd, EventSource::MqueueTimer, EventFlags::READ)
        .map_err(|e| anyhow::anyhow!("failed to subscribe mqueue timer: {e}"))?;

    libredox::call::setrens(0, 0)?;

    loop {
        let event = event_queue
            .next_event()
            .map_err(|e| anyhow::anyhow!("error occured in event queue: {e}"))?;

        match event.user_data {
            EventSource::ChanSocket => {
                // Channel scheme
                chan_handler.read_and_process_requests(&mut chan)?;
                chan_handler
                    .poll_all_requests(&mut chan)
                    .map_err(|e| anyhow::anyhow!("error occured in poll_all_requests: {e}"))?;
                chan_handler.write_responses()?;
            }
            EventSource::ShmSocket => {
                // Shared memory scheme
                shm_handler.read_and_process_requests(&mut shm)?;
                // shm is not a blocking scheme
                shm_handler.write_responses()?;
            }
            EventSource::SysvShmSocket => {
                sysvshm_handler.read_and_process_requests(&mut sysvshm)?;
                sysvshm_handler.write_responses()?;
            }
            EventSource::SysvMsgSocket => {
                sysvmsg_handler.read_and_process_requests(&mut sysvmsg)?;
                sysvmsg_handler.poll_all_requests(&mut sysvmsg)?;
                sysvmsg_handler.write_responses()?;
            }
            EventSource::SysvSemSocket => {
                sysvsem_handler.read_and_process_requests(&mut sysvsem)?;
                sysvsem_handler.poll_all_requests(&mut sysvsem)?;
                sysvsem_handler.write_responses()?;
            }
            source @ (EventSource::MqueueSocket | EventSource::MqueueTimer) => {
                if matches!(source, EventSource::MqueueSocket) {
                    mqueue_handler.read_and_process_requests(&mut mqueue)?;
                } else {
                    mqueue.timer_fired();
                }
                mqueue_handler.poll_all_requests(&mut mqueue)?;
                // Notifications no waiting receiver took the message of
                // complete their waiting reads.
                if mqueue.settle() {
                    mqueue_handler.poll_all_requests(&mut mqueue)?;
                }
                mqueue_handler.write_responses()?;
            }
        }
    }
}
