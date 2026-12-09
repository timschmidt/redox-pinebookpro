/* Raw high-speed UART receiver for U-Boot `go` on RK3399 (UART2, DW APB).
 *
 * Usage from U-Boot:  go <load-addr> <dest-hex>
 * Host then sends "PBPX" + u32 LE length + payload (scripts/pbp-send.py).
 * Returns the received length (or negative on timeout). The length is also
 * stored at dest-8 for scripting. Verify afterwards with `crc32`.
 */
typedef unsigned long u64;
typedef unsigned int u32;
typedef unsigned char u8;
#define UART 0xff1a0000UL
#define RBR (*(volatile u32 *)(UART + 0x00))
#define THR (*(volatile u32 *)(UART + 0x00))
#define LSR (*(volatile u32 *)(UART + 0x14))

static inline u64 cnt(void) { u64 v; __asm__ volatile("isb; mrs %0, cntvct_el0" : "=r"(v)); return v; }
static inline u64 frq(void) { u64 v; __asm__ volatile("mrs %0, cntfrq_el0" : "=r"(v)); return v; }

static u64 parse_hex(const char *s) {
    u64 v = 0;
    if (s[0] == '0' && (s[1] == 'x' || s[1] == 'X')) s += 2;
    for (; *s; s++) {
        u8 c = *s, d;
        if (c >= '0' && c <= '9') d = c - '0';
        else if (c >= 'a' && c <= 'f') d = c - 'a' + 10;
        else if (c >= 'A' && c <= 'F') d = c - 'A' + 10;
        else break;
        v = v * 16 + d;
    }
    return v;
}

static void putc_(u8 c) { while (!(LSR & 0x20)) {} THR = c; }

/* Returns byte or -1 on timeout (ticks). */
static inline int getc_(u64 timeout) {
    u64 start = cnt();
    while (!(LSR & 1)) {
        if (cnt() - start > timeout) return -1;
    }
    return RBR & 0xff;
}

long entry(int argc, char *const argv[]) {
    if (argc < 2) return -2;
    u8 *dst = (u8 *)parse_hex(argv[1]);
    u64 f = frq();
    /* Drain stale input, then announce readiness. */
    while (LSR & 1) (void)RBR;
    putc_('R'); putc_('D'); putc_('Y'); putc_('\n');
    u32 m = 0;
    for (;;) {
        int c = getc_(f * 30);
        if (c < 0) return -1;
        m = (m << 8) | (u32)c;
        if (m == 0x50425058) break; /* "PBPX" */
    }
    u32 len = 0;
    for (int i = 0; i < 4; i++) {
        int c = getc_(f * 2);
        if (c < 0) return -3;
        len |= (u32)c << (8 * i);
    }
    u64 to = f / 2;
    for (u32 i = 0; i < len; i++) {
        int c = getc_(to);
        if (c < 0) { *(volatile u64 *)(dst - 8) = i; return -4; }
        dst[i] = (u8)c;
    }
    *(volatile u64 *)(dst - 8) = len;
    putc_('O'); putc_('K'); putc_('\n');
    return len;
}
