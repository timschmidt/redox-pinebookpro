/* Redox diagnostic: real pthread-directed signals, register restoration, and
 * independent initialized TLS in two threads. These declarations match the
 * pinned relibc C ABI; no host headers or libc enter the executable. */
typedef void *pthread_t;
typedef void (*handler_t)(int);
extern pthread_t pthread_self(void);
extern int pthread_create(pthread_t *, const void *, void *(*)(void *), void *);
extern int pthread_join(pthread_t, void **);
extern int pthread_kill(pthread_t, int);
extern handler_t signal(int, handler_t);
extern int sched_yield(void);
extern long write(int, const void *, unsigned long);
extern void _exit(int) __attribute__((noreturn));
extern unsigned probe_signal_registers(unsigned);

_Atomic unsigned probe_request;
_Atomic unsigned probe_delivered;
static _Atomic unsigned sender_error;
static __thread unsigned long thread_value = 0x1122334455667788UL;
static pthread_t main_thread;

static void fail(void) {
    static const char message[] = "PBP_SIGNAL_REGS_FAIL\n";
    write(1, message, sizeof(message) - 1);
    _exit(1);
}

static void handler(int signo) {
    if (signo != 10)
        sender_error = 1;
    ++probe_delivered;
}

static void *sender(void *unused) {
    (void)unused;
    if (thread_value != 0x1122334455667788UL) {
        sender_error = 2;
        return (void *)1;
    }
    thread_value = 0x8877665544332211UL;
    for (unsigned i = 1; i <= 100; ++i) {
        while (probe_request < i)
            sched_yield();
        if (pthread_kill(main_thread, 10)) {
            sender_error = 3;
            return (void *)1;
        }
        while (probe_delivered < i)
            sched_yield();
    }
    return thread_value == 0x8877665544332211UL ? (void *)0 : (void *)1;
}

int main(void) {
    pthread_t thread;
    void *result = (void *)1;
    main_thread = pthread_self();
    if (signal(10, handler) == (handler_t)-1 ||
        pthread_create(&thread, (void *)0, sender, (void *)0))
        fail();
    for (unsigned i = 1; i <= 100; ++i)
        if (probe_signal_registers(i) || sender_error)
            fail();
    if (pthread_join(thread, &result) || result || probe_delivered != 100 ||
        sender_error || thread_value != 0x1122334455667788UL)
        fail();
    static const char message[] = "PBP_SIGNAL_REGS_OK\n";
    write(1, message, sizeof(message) - 1);
    return 0;
}
