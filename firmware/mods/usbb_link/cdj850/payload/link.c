/* SPDX-License-Identifier: GPL-2.0-or-later */
/*
 * usbb_link: the USB drive C served by USBdjLink over the rear USB-B port.
 *
 * usbb_link_poll     pool redirect of the MSC poll task's LUN getter 0x0C01C634
 *                    (about once a second). Fetches the computer's drive
 *                    list and attaches or detaches the selected export.
 * link_ui_tick       handles USB+PC and the drive selector in playertask.
 * usbb_link_driver   the volume's driver (vol+0x18): (vol, cmd, sector, buf,
 *                    count), count the low 16 bits of the stack word. Reads
 *                    and writes become NBD requests; the calling task waits.
 * usbb_link_irq      pool redirect of the USB function interrupt handler
 *                    0x0C10D298: the link's interface in the configuration
 *                    descriptor, its requests on EP0 and its two bulk pipes,
 *                    then the stock one.
 * usbb_link_enter_source  pool redirect in player_enter_usb_source: no USB-B
 *                    disconnect (message 29) while the link is up.
 *
 * The link is interface 5 of the stock configuration (MIDI, HID and audio
 * streaming, whose interface 1 owns EP1 OUT), vendor class, with two bulk
 * endpoints. The handler serves the longer configuration descriptor itself.
 * The wire (big-endian, NBD's request and simple reply):
 *   EP0 IN  0xC0/0x5B wLength 64  hello: "UDJL", version 2, the bulk IN and
 *                                 OUT endpoint addresses. A pending request
 *                                 is sent again.
 *   bulk IN  EP5 (0x85)           requests: magic 0x25609513, drive source,
 *                                 type (0 read, 1 write, 2 list), handle,
 *                                 byte offset, length, as one 28-byte packet;
 *                                 a write's data follows in 64-byte packets.
 *   bulk OUT EP4 (0x04)           replies: magic 0x67446698, error, handle,
 *                                 then read or list data.
 *
 * Addresses: USBdjLink docs/cdj850-block-layer.md (MAIN 1.13).
 */
#include "c850_ui.h"
#include "phase_meter.h"
#include "shared_media.h"
#include "tempo_sync.h"

enum {
    SECTOR = 512, LETTER = 'C', MODE_HOST = 1, MODE_FUNCTION = 2,
    TIMEOUT_MS = 5000, CHORD_MS = 250, RELEASE_MS = 60,
    MAX_DRIVES = 8, NAME_UNITS = 32, MATRIX_ROWS = 3,
    DRIVE_BYTES = 4 + NAME_UNITS * 2, LIST_BYTES = 4 + MAX_DRIVES * DRIVE_BYTES,
    COMPUTER_DRIVE = 1, LIVE_LIST = 1, SHARE_METADATA = 2,
};

enum { MOUNTED, OFF, SWITCHING, LIST, MOUNTING, DETACHING, EXITING, SWITCH_VIA_HOST };

/* --- MAIN 1.13 --- */
#define VOL0            ((u8 *)0x0C8167E0)      /* slot 0's volume, 0x1E4 bytes */
#define SLOT_STATE      ((volatile u32 *)0x0C836BC8)
#define SLOT_LETTER     ((volatile u8 *)0x0C806758)
#define SLOT_LUN        ((volatile u32 *)0x0C8169C4)
#define FAT_CACHE0      ((void *)0x0C80675C)    /* 0x10084 bytes */
#define DIR_CACHE0      ((void *)0x0C8169C8)    /* 0x20000 bytes */
#define DIR_SECT0       ((void *)0x0C8369C8)
#define USB_LAST_ERR    C850_U32(0x0C1E12D8)    /* set to -1 by 0x0C10EDAC */
#define USB_MODE        C850_U32(0x0CEE505C)    /* 1 host (USB-A), 2 function (USB-B), 3 paused */
#define PANEL_SOURCES   C850_U16(0x0CE6C992)    /* panel word 3, PC=1 USB=2 DISC=4 */
#define PANEL_ENTER     (C850_U16(0x0CE6C98C) & 0x100u)
#define SELECT_KEYS     C850_U16(0x0CE6CA32)    /* rotary press at bit 8 */
#define ROTARY          C850_U16(0x0CE6CA36)
#define ROTARY_PREV     C850_U16(0x0CE6CA38)
#define PC_DISPLAY      C850_U8(0x0C1E109F)
#define MATRIX_HEADER   ((volatile u8 *)0x0C9D07D0)

#define find_drive          C850_FN(0x0C01D34A, void *, (int letter))
#define lun_get             C850_FN(0x0C01C634, void *, (int idx))
#define ini_disk_sect       C850_FN(0x0C099510, int, (u8 *vol, int letter, void *drv, u32 arg, int removable, int sector_size))
#define ini_cache           C850_FN(0x0C094998, int, (u8 *vol, void *cache, u32 size))
#define ini_blk_cache_dir   C850_FN(0x0C094BCE, int, (u8 *vol, void *buf, u32 size, int n, void *sect))
#define refresh_cache       C850_FN(0x0C09505C, int, (u8 *vol))
#define set_partition       C850_FN(0x0C0986C6, void, (u8 *vol, int idx))
#define ct_mount_disk       C850_FN(0x0C099802, int, (u8 *vol))
#define drive_register      C850_FN(0x0C10E094, void, (int letter, int type, int a, int b))
#define mount_notify        C850_FN(0x0C10DB3A, void, (void))
#define unmount_notify      C850_FN(0x0C10DBA6, void, (void))
#define close_drive_files   C850_FN(0x0C01D376, void, (int letter))
#define fat_lock            C850_FN(0x0C099E6C, void, (void))
#define fat_unmount         C850_FN(0x0C099998, void, (u8 *vol))
#define fat_unlock          C850_FN(0x0C099E8A, void, (void))
#define unlink_volume       C850_FN(0x0C01D314, void, (int letter))
#define drive_unregister    C850_FN(0x0C10E0E0, void, (int letter))
#define check_sector        C850_FN(0x0C098830, int, (u8 *vol, u8 *buf))
#define check_boot          C850_FN(0x0C098748, int, (u8 *vol, u8 *buf))
#define check_fsinfo        C850_FN(0x0C098724, int, (u8 *vol, u8 *buf))
#define delay_ms            C850_FN(0x0C0CE5E8, void, (u32 ms))
/* Message 31 to the USB task (mailbox 9), as entering PC mode sends: the task
 * unmounts C, waits for no stick (0x0CEE7804 == 2), then switches the
 * controller to the B port and starts the function stack (0x0C10B2B6). */
#define usb_task_pc_switch  C850_FN(0x0C10B4FE, void, (void))
/* Message 29, sent on entering the USB source; in function mode it
 * soft-disconnects USB-B (0x0C0D1A90), as leaving PC mode should. */
#define usb_task_enter_source C850_FN(0x0C10B432, void, (void))
#define player_enter_usb     C850_FN(0x0C0EEFB0, void, (void))
#define panel_encode         C850_FN(0x0C0FC136, unsigned, (const u16 *, u8 *, unsigned))
#define display_build_rows   C850_FN(0x0C066046, void, (void))
#define usb_function_irq    C850_FN(0x0C10D298, void, (void))
#define irq_save            C850_FN(0x0C0C688A, u32, (void))
#define irq_restore         C850_FN(0x0C0C6894, void, (u32 sr))
/* The stock configuration descriptor (interfaces 0-4), 198 bytes. */
#define STOCK_CONFIG        ((const u8 *)0x0C1E0874)

/* --- SH7263 USB module, the CDJ-850's offsets --- */
#define USB_REG(off)    C850_U16(0xFFFC1C00u + (off))
#define CFIFO           C850_U8(0xFFFC1C10u)
#define CFIFOSEL        USB_REG(0x1E)
#define CFIFOCTR        USB_REG(0x20)
#define INTENB0         USB_REG(0x30)
#define BRDYENB         USB_REG(0x36)
#define BEMPENB         USB_REG(0x3A)
#define INTSTS0         USB_REG(0x40)
#define BRDYSTS         USB_REG(0x46)
#define BEMPSTS         USB_REG(0x4A)
#define USBREQ          USB_REG(0x54)
#define USBVAL          USB_REG(0x56)
#define USBINDX         USB_REG(0x58)
#define USBLENG         USB_REG(0x5A)
#define DCPCTR          USB_REG(0x60)
#define PIPESEL         USB_REG(0x64)
#define PIPECFG         USB_REG(0x66)
#define PIPEBUF         USB_REG(0x68)
#define PIPEMAXP        USB_REG(0x6A)
#define PIPECTR(n)      USB_REG(0x70 + 2 * ((n) - 1))

enum {
    /* Pipes 3 (bulk IN EP3), 6 (interrupt OUT EP6) and 7 (interrupt IN EP7)
     * are the stock ones in PC mode; pipes 4 and 5 are free. */
    OUT_PIPE = 4, OUT_EP = 0x04, IN_PIPE = 5, IN_EP = 0x85,
    LINK_IF = 5, BULK_PACKET = 64, HEADER_BYTES = 28,
    STOCK_CONFIG_LEN = 198, CONFIG_LEN = 198 + 9 + 7 + 7,
    REQ_HELLO = 0x5BC0, REQ_STATE = 0x5DC0, STATE_BYTES = 64, REQ_GET_DESCRIPTOR = 0x0680, REQ_GET_INTERFACE = 0x0A81,
    REQ_SET_INTERFACE = 0x0B01, REQ_CLEAR_EP_FEATURE = 0x0102,
    REQ_PHASE = 0x5EC0, PHASE_BYTES = 16, TEMPO_BYTES = 20, BEAT_CONTROL_BYTES = 24,
    PHASE_CAPABILITY = 1, TEMPO_CAPABILITY = 2, BEAT_CONTROL_CAPABILITY = 4,
    PERSIST_CAPABILITY = 8,
    HELLO_BYTES = 64, EP0_PACKET = 64,
    VALID = 0x0008, CTSQ_MASK = 7, DVSQ_MASK = 0x70, CONFIGURED = 0x30, VBUS_PRESENT = 0x80,
    BRDY = 0x0100, BEMP = 0x0400, CTRT = 0x0800,
    READ_DATA = 1, READ_STATUS = 2,
    FIFO_TX = 0x20, FIFO_BVAL = 0x8000, FIFO_BCLR = 0x4000, FIFO_FRDY = 0x2000,
    FIFO_DTLN = 0x0FFF, FIFO_SEL_MASK = 0x002F,       /* ISEL and all of CURPIPE */
    FIFO_MBW = 0x0C00, SELECT_SETTLE = 200, DRAIN_PACKETS = 16, CFIFO_SPIN = 100000, PIPE_SPIN = 10000,
    EP0_SPIN = 100000,                          /* BEMP polls between packets */
    PID_BUF = 1, PID_STALL = 2, CCPL = 4, PIPE_ACLRM = 0x0200, PIPE_SQCLR = 0x0100, PIPE_BSTS = 0x8000,
    CFG_BULK = 0x4000, CFG_DBLB = 0x0200, CFG_TX = 0x0010, DVSQ_ADDRESS = 0x20,
};

/* Both link pipes are double-buffered (DBLB), two 64-byte buffers each, inside
 * blocks 0x40-0x48 that the link has used since 1.28 (in PC mode the stock
 * pipes 3, 6 and 7 use blocks 0x0B, 4 and 5). With one buffer the host's next
 * packet is refused (NAK) until the interrupt handler has read the last one
 * out, and the host retries it only later. With two the host fills one
 * buffer while the deck reads the other. */
enum {
    OUT_CFG = CFG_BULK | CFG_DBLB | (OUT_EP & 0xF), OUT_BUF = 0x40,
    IN_CFG = CFG_BULK | CFG_DBLB | CFG_TX | (IN_EP & 0xF), IN_BUF = 0x42,
    CFG_MASK = 0xC21F, BUF_MASK = 0x7CFF, PID_MASK = 3,
};

enum { REQUEST_MAGIC = 0x25609513, REPLY_MAGIC = 0x67446698, HELLO_MAGIC = 0x55444A4C };
enum { NBD_READ = 0, NBD_WRITE = 1, GET_DRIVES = 2, EXCHANGE_METADATA = 3 };
enum { IDLE, PENDING, POSTED, DONE };

#define V32(vol, off)   (*(volatile u32 *)((vol) + (off)))

/* Read by the emulator check (gdb or QMP). */
volatile int usbb_link_status = OFF;
volatile int usbb_link_mount_error;
volatile unsigned usbb_link_drives, usbb_link_drive;
volatile u32 usbb_link_polls, usbb_link_hellos, usbb_link_posts;
volatile u32 usbb_link_reads, usbb_link_read_sectors;
volatile u32 usbb_link_writes, usbb_link_write_sectors;
volatile u32 usbb_link_timeouts, usbb_link_errors, usbb_link_rx_bad, usbb_link_other;
/* At the last timeout: request state, header due, bytes of data left; then
 * BRDYENB:BRDYSTS and PIPE5CTR:CFIFOCTR (selected on pipe 5). */
volatile u32 usbb_link_stall[3];
/* Link pipe FIFO selects that missed FRDY, and OUT buffers read. */
volatile u32 usbb_link_select_misses, usbb_link_receives;
/* Times the stock code was found to have changed a link pipe. */
volatile u32 usbb_link_pipe_fixes, usbb_link_pipe_resets;

static struct {
    volatile u32 state;
    u32 type, handle, sector, bytes;
    unsigned drive;
    u8 *buf;
    volatile int result;
} req;
static u32 next_handle;
static volatile unsigned host_ready;
static volatile unsigned lost_host;
static u32 host_session;
static volatile u32 phase_local, phase_local_at, phase_local_bpm;
static volatile u32 phase_local_track, phase_local_flags;
static volatile u32 phase_peer, phase_peer_at, tempo_reference;
static volatile unsigned want_exit;
static volatile unsigned cursor;
static unsigned enter_held;
static unsigned chord_state;
static unsigned single_key;
static u32 chord_deadline;
static unsigned held_keys;
static u32 key_seen_ms[2];
static u32 list_retry;
static volatile unsigned live_list;
static unsigned share_metadata;
static u32 metadata_retry;
static volatile unsigned reopen_browse;
static volatile u32 mount_error_until;
struct drive_row {
    u16 source;
    u8 len;
    u8 name[NAME_UNITS];
};
static struct drive_row drive_lists[2][MAX_DRIVES];
static volatile unsigned drive_bank;

static u8 wire_list[LIST_BYTES] __attribute__((aligned(4)));
static u8 check_buf[SECTOR] __attribute__((aligned(4)));

/* --- interrupt side --- */

static unsigned pipe_ready;
#define LINK_PIPE_BITS ((1u << OUT_PIPE) | (1u << IN_PIPE))

static int link_active(void)
{
    return usbb_link_status != OFF && usbb_link_status != EXITING &&
           usbb_link_status != SWITCH_VIA_HOST;
}

static void pipe_restart(unsigned pipe)
{
    PIPECTR(pipe) = 0;                          /* NAK */
    PIPECTR(pipe) = PIPE_ACLRM;
    PIPECTR(pipe) = 0;
    PIPECTR(pipe) = PIPE_SQCLR;
    BRDYSTS = (u16)~(1u << pipe);
    PIPECTR(pipe) = PID_BUF;
}

static void link_pipe_setup(void)
{
    u16 sel = PIPESEL;

    PIPECTR(OUT_PIPE) = 0;                      /* NAK while configuring */
    PIPECTR(IN_PIPE) = 0;
    PIPESEL = OUT_PIPE;
    PIPECFG = OUT_CFG;                          /* bulk, receive */
    PIPEBUF = OUT_BUF;                          /* 2 x 64 bytes at block 0x40 */
    PIPEMAXP = BULK_PACKET;
    PIPESEL = IN_PIPE;
    PIPECFG = IN_CFG;
    PIPEBUF = IN_BUF;                           /* 2 x 64 bytes at block 0x42 */
    PIPEMAXP = BULK_PACKET;
    PIPESEL = sel;
    pipe_restart(OUT_PIPE);
    pipe_restart(IN_PIPE);
    BRDYENB |= LINK_PIPE_BITS;
    INTENB0 |= BRDY;
    pipe_ready = 1;
}

/* Reply parser: 4 header words, then a read's data. */
static u32 rx_hdr[4];
static unsigned rx_words;
static u32 rx_left;
static u8 *rx_dst;

static void finish(int result)
{
    req.result = result;
    req.state = DONE;
}

static void rx_word(u32 w)
{
    if (rx_left) {
        u8 *d = rx_dst;
        d[0] = w >> 24;
        d[1] = w >> 16;
        d[2] = w >> 8;
        d[3] = w;
        rx_dst = d + 4;
        if (!(rx_left -= 4))
            finish(0);
        return;
    }
    if (rx_words == 0 && w != REPLY_MAGIC) {
        usbb_link_rx_bad++;
        return;
    }
    rx_hdr[rx_words++] = w;
    if (rx_words < 4)
        return;
    rx_words = 0;
    if (req.state != POSTED || rx_hdr[2] != 0 || rx_hdr[3] != req.handle) {
        usbb_link_rx_bad++;
        return;
    }
    if (rx_hdr[1]) {
        finish(-1);
    } else if (req.type != NBD_WRITE) {
        rx_dst = req.buf;
        rx_left = req.bytes;
    } else {
        finish(0);
    }
}

/* Bytes of the reply stream, gathered into big-endian words across packets. */
static u32 rx_acc;
static unsigned rx_bytes;

/* The fixed wait of the stock select helper 0x0C0021C4 (a 100-step loop on
 * the stack) after a port switch: until it passes, FRDY can still describe
 * the port's previous pipe or direction. */
static void select_settle(void)
{
    volatile unsigned n;

    for (n = 0; n < SELECT_SETTLE; n++)
        ;
}

/* Points CFIFO at a link pipe and waits until it is ready. The link used
 * D1FIFO up to 1.33, but the stock code runs DMA through D1FIFO (it sets and
 * clears DREQE there), and on a deck every request header sent through it
 * arrived empty. CFIFO is the port the stock code itself writes bytes to,
 * and the EP0 replies through it arrive whole. ISEL stays clear: a pipe's
 * direction comes from its PIPECFG. */
static int cfifo_pipe(unsigned pipe)
{
    unsigned i;

    CFIFOSEL = (CFIFOSEL & ~FIFO_SEL_MASK) | pipe;
    select_settle();
    CFIFOSEL &= ~FIFO_MBW;                      /* 8-bit access */
    for (i = 0; i < PIPE_SPIN && !(CFIFOCTR & FIFO_FRDY); i++)
        ;
    return (CFIFOCTR & FIFO_FRDY) != 0;
}

/* Gives CFIFO back to the pipe the stock code had selected, settled, so
 * that stock code interrupted between its select and its writes finds the
 * port ready again. */
static void cfifo_restore(u16 sel)
{
    CFIFOSEL = sel;
    select_settle();
}

/* After a buffer of the selected pipe is done the port moves to the pipe's
 * other buffer by itself; BSTS says whether that one is ready, FRDY follows. */
static int next_buffer(unsigned pipe)
{
    unsigned i;

    if (!(PIPECTR(pipe) & PIPE_BSTS))
        return 0;
    for (i = 0; i < PIPE_SPIN && !(CFIFOCTR & FIFO_FRDY); i++)
        ;
    return (CFIFOCTR & FIFO_FRDY) != 0;
}

static void link_receive(void)
{
    u16 sel = CFIFOSEL;
    unsigned n, packets = 0;

    BRDYSTS = (u16)~(1u << OUT_PIPE);
    if (!cfifo_pipe(OUT_PIPE)) {
        usbb_link_select_misses++;
        /* No new BRDY comes for data already waiting: link_poll() and the
         * next interrupt see it in PIPE4CTR BSTS and try again. Up to 1.34
         * the data stayed there, the computer's reply stopped, and the
         * deck's request timed out ("cannot access library"). */
        cfifo_restore(sel);
        return;
    }
    /* Every packet already here, behind one port switch: the host fills
     * one buffer while this reads the other. */
    do {
        n = CFIFOCTR & FIFO_DTLN;
        usbb_link_receives++;
        while (n--) {
            rx_acc = (rx_acc << 8) | CFIFO;
            if (++rx_bytes == 4) {
                rx_bytes = 0;
                rx_word(rx_acc);
            }
        }
    } while (++packets < DRAIN_PACKETS && next_buffer(OUT_PIPE));
    cfifo_restore(sel);
}

/* EP0 IN data stages: the hello and the configuration descriptor. */
static u8 hello_pkt[HELLO_BYTES] __attribute__((aligned(4)));
static u8 config[CONFIG_LEN] __attribute__((aligned(4)));
static u8 one_byte;
static const u8 *tx_src;
static unsigned tx_pos, tx_len, tx_active, tx_idle_ctrt;
static u16 saved_bemp, saved_inten;

static void put32(u8 *p, u32 v)
{
    p[0] = v >> 24;
    p[1] = v >> 16;
    p[2] = v >> 8;
    p[3] = v;
}

/* Bulk IN: the posted request's header packet, then a write's data. Runs in
 * the interrupt handler, or on the task side with interrupts masked. */
static u8 header[HEADER_BYTES] __attribute__((aligned(4)));
static unsigned header_due;
static const u8 *in_src;
static u32 in_left;

static void in_next(void)
{
    u16 sel = CFIFOSEL;
    unsigned i, n, packets = 0;

    if (!pipe_ready || (!header_due && !in_left))
        return;
    if (cfifo_pipe(IN_PIPE)) do {
        /* Up to both buffers: the host takes one while the other fills. */
        if (header_due) {
            header_due = 0;
            for (i = 0; i < HEADER_BYTES; i++)
                CFIFO = header[i];
            CFIFOCTR = FIFO_BVAL;               /* a short packet ends it */
        } else {
            n = in_left < BULK_PACKET ? in_left : BULK_PACKET;
            for (i = 0; i < n; i++)
                CFIFO = in_src[i];
            in_src += n;
            in_left -= n;
            if (n < BULK_PACKET)
                CFIFOCTR = FIFO_BVAL;
        }
    } while (++packets < 2 && (header_due || in_left) && next_buffer(IN_PIPE));
    cfifo_restore(sel);
}

/* Moves link data whenever a pipe is ready, BRDY or not: also after a FIFO
 * select that timed out, which leaves no BRDY to come. BSTS says whether the
 * OUT pipe holds data and whether the IN pipe can take a packet, without
 * selecting either. Runs in the interrupt handler, or with interrupts masked
 * while a request waits. */
static int pipe_intact(unsigned pipe, unsigned cfg, unsigned buf)
{
    PIPESEL = pipe;
    return (PIPECFG & CFG_MASK) == cfg && (PIPEBUF & BUF_MASK) == buf &&
           (PIPEMAXP & 0x07FF) == BULK_PACKET;
}

/* The stock code has generic pipe start and stop routines (0x0C002D08,
 * 0x0C002D42: BRDYENB bit, PID). On a deck something in it stopped pipe 4
 * while the link was up (PIPE4CTR NAK, its BRDYENB bit cleared): the
 * computer's reply then waited until the request timed out. Put the link's
 * pipes back whenever that happens. */
static void link_guard(void)
{
    u16 sel;
    int intact;

    if ((BRDYENB & LINK_PIPE_BITS) == LINK_PIPE_BITS &&
        (PIPECTR(OUT_PIPE) & PID_MASK) == PID_BUF &&
        (PIPECTR(IN_PIPE) & PID_MASK) == PID_BUF)
        return;
    sel = PIPESEL;
    intact = pipe_intact(OUT_PIPE, OUT_CFG, OUT_BUF) && pipe_intact(IN_PIPE, IN_CFG, IN_BUF);
    PIPESEL = sel;
    if (!intact) {
        /* Reconfigured for something else: start over. The computer sees
         * its transfer stall and says hello again. */
        usbb_link_pipe_resets++;
        link_pipe_setup();
        return;
    }
    usbb_link_pipe_fixes++;
    BRDYENB |= LINK_PIPE_BITS;
    INTENB0 |= BRDY;
    if ((PIPECTR(OUT_PIPE) & PID_MASK) != PID_BUF)
        PIPECTR(OUT_PIPE) = PID_BUF;
    if ((PIPECTR(IN_PIPE) & PID_MASK) != PID_BUF)
        PIPECTR(IN_PIPE) = PID_BUF;
}

static void link_poll(void)
{
    if (!pipe_ready)
        return;
    link_guard();
    /* link_receive() takes every packet already here, up to DRAIN_PACKETS. */
    if ((BRDYSTS & (1u << OUT_PIPE)) || (PIPECTR(OUT_PIPE) & PIPE_BSTS))
        link_receive();
    if ((header_due || in_left) && (PIPECTR(IN_PIPE) & PIPE_BSTS))
        in_next();
}

/* Hand the pending request to the computer. */
static void post(void)
{
    u8 *p = header;
    unsigned i;

    if (req.state != PENDING || !pipe_ready || !host_ready || lost_host)
        return;
    for (i = 0; i < HEADER_BYTES; i++)
        p[i] = 0;
    put32(p, REQUEST_MAGIC);
    p[4] = req.drive >> 8;
    p[5] = req.drive;
    p[7] = req.type;
    put32(p + 12, req.handle);
    put32(p + 16, req.sector >> 23);
    put32(p + 20, req.sector << 9);
    put32(p + 24, req.bytes);
    rx_words = rx_left = rx_bytes = 0;
    in_src = req.buf;
    in_left = req.type == NBD_WRITE || req.type == EXCHANGE_METADATA ? req.bytes : 0;
    header_due = 1;
    req.state = POSTED;
    usbb_link_posts++;
    in_next();
}

/* Points CFIFO at the DCP for writing and waits until it takes data, as the
 * stock helper 0x0C0021C4 does: on the real controller the port switch is not
 * immediate, and bytes written before FRDY are lost. */
static int cfifo_tx(void)
{
    unsigned i;

    /* ISEL and CURPIPE. The stock helper clears only 0x27 (pipes 0-7); a
     * pipe 8 or 9 left selected would turn the DCP into pipe 8. */
    CFIFOSEL = (CFIFOSEL & ~FIFO_SEL_MASK) | FIFO_TX;
    select_settle();
    CFIFOSEL &= ~FIFO_MBW;                      /* 8-bit access, as the stock CFIFO code */
    /* Empty the DCP buffer first, as Linux's r8a66597 driver does before every
     * EP0 IN packet: a reply left in it (an earlier stage the host abandoned)
     * keeps FRDY low for good. 1.29 wrote over such leftovers (hellos with
     * descriptor bytes in front); 1.30 and 1.31 waited for FRDY and stalled.
     * Callers only send once the last packet has left, so nothing is lost. */
    CFIFOCTR = FIFO_BCLR;
    for (i = 0; i < CFIFO_SPIN && !(CFIFOCTR & FIFO_FRDY); i++)
        ;
    return (CFIFOCTR & FIFO_FRDY) != 0;
}

/* The next packet of the EP0 IN data stage; 0 if the FIFO did not take it. */
static int send_packet(void)
{
    u16 fifo = CFIFOSEL;
    unsigned end = tx_pos + EP0_PACKET;
    int ok;

    if (end > tx_len)
        end = tx_len;
    /* Stock MIDI/HID activity selects other pipes between EP0 interrupts. */
    ok = cfifo_tx();
    if (ok) {
        int short_packet = end - tx_pos < EP0_PACKET;

        BEMPSTS = (u16)~1u;
        while (tx_pos < end)
            CFIFO = tx_src[tx_pos++];
        if (short_packet)
            CFIFOCTR = FIFO_BVAL;               /* a short packet ends the stage */
    }
    cfifo_restore(fifo);
    return ok;
}

static void ep0_release(void)
{
    BEMPSTS = (u16)~1u;
    BEMPENB = (BEMPENB & ~1u) | saved_bemp;
    INTENB0 = (INTENB0 & ~BEMP) | saved_inten;
    tx_active = 0;
}

/* Sends an EP0 IN data stage. The packets after the first go out here, each
 * once the last one has left (BEMP), as long as the host keeps reading; the
 * pipe 0 BEMP interrupt sends any that remain after EP0_SPIN reads. */
static void ep0_in(const u8 *src, unsigned len)
{
    u16 fifo = CFIFOSEL;
    unsigned spin;

    saved_bemp = BEMPENB & 1;
    saved_inten = INTENB0 & BEMP;
    tx_src = src;
    tx_len = len;
    tx_pos = 0;
    if (!cfifo_tx()) {
        /* Never answer with whatever the buffer holds: a stall makes the
         * computer ask again. */
        cfifo_restore(fifo);
        DCPCTR = PID_STALL;
        return;
    }
    tx_active = 1;
    BEMPSTS = (u16)~1u;
    BEMPENB |= 1;
    INTENB0 |= BEMP;
    if (!send_packet()) {
        ep0_release();
        cfifo_restore(fifo);
        DCPCTR = PID_STALL;
        return;
    }
    DCPCTR = PID_BUF;
    for (spin = 0; tx_pos < tx_len && spin < EP0_SPIN; spin++) {
        u16 status = INTSTS0;

        if ((status & VALID) || (status & CTSQ_MASK) != READ_DATA)
            break;                              /* a new setup, or the host stopped */
        if (BEMPSTS & 1) {
            if (!send_packet())
                break;
            spin = 0;
        }
    }
    cfifo_restore(fifo);
}

static void serve_hello(u32 session)
{
    u8 *p = hello_pkt;
    unsigned i;

    for (i = 0; i < HELLO_BYTES; i++)
        p[i] = 0;
    put32(p, HELLO_MAGIC);
    p[4] = 2;
    p[5] = IN_EP;
    p[6] = OUT_EP;
    p[7] = PHASE_CAPABILITY | TEMPO_CAPABILITY | BEAT_CONTROL_CAPABILITY |
           PERSIST_CAPABILITY;
    usbb_link_hellos++;
    if (host_ready && host_session != session) {
        lost_host = 1;
        phase_peer = 0;
        tempo_reference = 0;
        if (req.state == POSTED || req.state == PENDING)
            finish(-1);
    }
    host_session = session;
    host_ready = 1;
    /* A computer that comes back finds the pending request again. */
    header_due = in_left = 0;
    if (pipe_ready) {
        pipe_restart(IN_PIPE);
        pipe_restart(OUT_PIPE);
    }
    if (req.state == POSTED)
        req.state = PENDING;
    ep0_in(p, HELLO_BYTES);
    post();
}

/* The stock configuration with the link's interface appended. */
static const u8 *link_config(void)
{
    static const u8 tail[] = {
        9, 4, LINK_IF, 0, 2, 0xFF, 0, 0, 0,                 /* vendor interface */
        7, 5, OUT_EP, 2, BULK_PACKET, 0, 0,                 /* bulk OUT */
        7, 5, IN_EP, 2, BULK_PACKET, 0, 0,                  /* bulk IN */
    };
    unsigned i;

    if (STOCK_CONFIG[0] != 9 || STOCK_CONFIG[1] != 2 || STOCK_CONFIG[2] != STOCK_CONFIG_LEN ||
        STOCK_CONFIG[3] != 0 || STOCK_CONFIG[4] != LINK_IF)
        return 0;
    for (i = 0; i < STOCK_CONFIG_LEN; i++)
        config[i] = STOCK_CONFIG[i];
    for (i = 0; i < sizeof(tail); i++)
        config[STOCK_CONFIG_LEN + i] = tail[i];
    config[2] = CONFIG_LEN;
    config[3] = CONFIG_LEN >> 8;
    config[4] = LINK_IF + 1;
    return config;
}

static void ack(void)
{
    tx_idle_ctrt = 1;
    DCPCTR = PID_BUF | CCPL;
}

/* A request the link answers: 1 handled (or stalled), 0 not ours. */
/* EP0 IN 0xC0/0x5D: the link's state for the computer's log, read when a
 * transfer stalls. Big-endian words; changes nothing. */
static u8 state_pkt[STATE_BYTES] __attribute__((aligned(4)));
static u8 phase_pkt[BEAT_CONTROL_BYTES] __attribute__((aligned(4)));

static void serve_phase(u32 value, u32 index, unsigned length)
{
    u32 now = C850_TICK_MS;
    int mounted = usbb_link_status == MOUNTED && !lost_host;
    u32 period = index;

    tempo_reference = 0;
    if (length >= TEMPO_BYTES) {
        u32 bpm = index & TEMPO_REF_BPM_MASK;
        u32 flags = usbb_tempo_requested();

        period = bpm ? (1500000u + bpm / 2u) / bpm : 0;
        if (mounted)
            tempo_reference = TEMPO_REF_SUPPORTED | index;
        if (length == BEAT_CONTROL_BYTES) {
            if (mounted) {
                tempo_reference |= TEMPO_REF_BEAT_CONTROL;
                if (value & 0x1000u)
                    tempo_reference |= TEMPO_REF_REVISION;
            }
            flags = phase_local_flags;
            put32(phase_pkt + 20, mounted ? phase_local_track : 0);
        }
        put32(phase_pkt + 16, mounted ? flags << 16 | phase_local_bpm : 0);
    }
    phase_peer = mounted && period >= 100u && period <= 3000u ?
                 (value & PHASE_MASK) << 16 | period : 0;
    phase_peer_at = now;
    put32(phase_pkt, 0x55444A50u); /* UDJP */
    put32(phase_pkt + 4, value << 16 | index);
    put32(phase_pkt + 8, mounted ? phase_local : 0);
    put32(phase_pkt + 12, now - phase_local_at);
    ep0_in(phase_pkt, length);
}

u32 usbb_tempo_reference(u32 *peer_phase)
{
    u32 sr = irq_save();
    u32 clock = phase_peer;
    u32 reference = tempo_reference;
    u32 age = C850_TICK_MS - phase_peer_at;
    int mounted = usbb_link_status == MOUNTED && host_ready && !lost_host;
    irq_restore(sr);
    *peer_phase = 0;
    if (!mounted)
        return 0;
    if (age > PHASE_MAX_AGE_MS)
        /* A missed poll invalidates timing. The role lasts until the next
         * control report or detach. Legacy replies used a single lease. */
        return reference & TEMPO_REF_BEAT_CONTROL ? reference & ~TEMPO_REF_BPM_MASK : 0;
    if (clock) {
        u32 period = clock & 0xFFFFu;
        u32 phase = ((clock >> 16) + age * PHASE_BEAT / period) & PHASE_MASK;
        *peer_phase = phase << 16 | period;
    }
    return reference;
}

u32 usbb_phase_peer(void)
{
    u32 clock;

    usbb_tempo_reference(&clock);
    return clock;
}

static void serve_state(unsigned length)
{
    u8 *p = state_pkt;

    put32(p + 0, 0x55444A53);                   /* "UDJS" */
    put32(p + 4, (u32)PIPECTR(OUT_PIPE) << 16 | PIPECTR(IN_PIPE));
    put32(p + 8, (u32)CFIFOSEL << 16 | CFIFOCTR);
    put32(p + 12, (u32)BRDYSTS << 16 | BRDYENB);
    put32(p + 16, (u32)INTENB0 << 16 | INTSTS0);
    put32(p + 20, req.state << 28 | header_due << 24 | (in_left & 0xFFFFFF));
    put32(p + 24, rx_words << 28 | rx_bytes << 24 | (rx_left & 0xFFFFFF));
    put32(p + 28, (u32)USB_REG(0x24) << 16 | USB_REG(0x2A));  /* D0FIFOSEL, D1FIFOSEL */
    put32(p + 32, usbb_link_hellos);
    put32(p + 36, usbb_link_posts);
    put32(p + 40, usbb_link_timeouts);
    put32(p + 44, usbb_link_rx_bad);
    put32(p + 48, usbb_link_select_misses);
    put32(p + 52, usbb_link_receives);
    put32(p + 56, usbb_link_pipe_fixes << 16 | (usbb_link_pipe_resets & 0xFFFF));
    put32(p + 60, usbb_link_stall[2]);
    ep0_in(p, length < STATE_BYTES ? length : STATE_BYTES);
}

static int link_setup(int configured)
{
    unsigned request = USBREQ, value = USBVAL, index = USBINDX, length = USBLENG;
    const u8 *desc;

    if (request == REQ_GET_DESCRIPTOR && value == 0x0200 && link_active()) {
        if (!(desc = link_config()))
            return 0;
        INTSTS0 = (u16)~(CTRT | VALID);
        ep0_in(desc, length < CONFIG_LEN ? length : CONFIG_LEN);
        return 1;
    }
    if (link_active() && request == REQ_SET_INTERFACE && index == LINK_IF) {
        INTSTS0 = (u16)~(CTRT | VALID);
        if (value || !configured) {
            DCPCTR = PID_STALL;
        } else {
            pipe_restart(OUT_PIPE);
            pipe_restart(IN_PIPE);
            ack();
        }
        return 1;
    }
    if (link_active() && request == REQ_GET_INTERFACE && index == LINK_IF && length == 1) {
        INTSTS0 = (u16)~(CTRT | VALID);
        one_byte = 0;
        ep0_in(&one_byte, 1);
        return 1;
    }
    if (link_active() && request == REQ_CLEAR_EP_FEATURE && value == 0 &&
        (index == OUT_EP || index == IN_EP) &&
        configured) {
        INTSTS0 = (u16)~(CTRT | VALID);
        if (pipe_ready) {
            unsigned pipe = index == OUT_EP ? OUT_PIPE : IN_PIPE;
            PIPECTR(pipe) = 0;
            PIPECTR(pipe) = PIPE_SQCLR;
            PIPECTR(pipe) = PID_BUF;
        }
        ack();
        return 1;
    }
    if (request == REQ_STATE && link_active()) {
        INTSTS0 = (u16)~(CTRT | VALID);
        serve_state(length);
        return 1;
    }
    if (request == REQ_PHASE && link_active()) {
        INTSTS0 = (u16)~(CTRT | VALID);
        if (configured && host_ready &&
            (length == PHASE_BYTES || length == TEMPO_BYTES || length == BEAT_CONTROL_BYTES))
            serve_phase(value, index, length);
        else
            DCPCTR = PID_STALL;
        return 1;
    }
    if (request != REQ_HELLO)
        return 0;
    INTSTS0 = (u16)~(CTRT | VALID);
    if (length == HELLO_BYTES && configured && link_active())
        serve_hello((u32)index << 16 | value);
    else
        DCPCTR = PID_STALL;
    return 1;
}

void usbb_link_irq(void)
{
    u16 status = INTSTS0;
    unsigned stage = status & CTSQ_MASK, dvsq = status & DVSQ_MASK;
    int configured = dvsq == CONFIGURED && (status & VBUS_PRESENT);

    if (!configured || !link_active()) {
        if (host_ready) {
            host_ready = 0;
            lost_host = 1;
            if (req.state == POSTED || req.state == PENDING)
                finish(-1);
        }
        pipe_ready = 0;
        header_due = in_left = 0;
        rx_words = rx_left = rx_bytes = 0;
        /* A bus reset ends any EP0 transfer of ours. */
        if (dvsq < DVSQ_ADDRESS) {
            tx_idle_ctrt = 0;
            if (tx_active)
                ep0_release();
        }
    } else {
        if (!pipe_ready)
            link_pipe_setup();
        if (BRDYSTS & (1u << IN_PIPE))
            BRDYSTS = (u16)~(1u << IN_PIPE);
        link_poll();
        post();
    }

    status = INTSTS0;
    stage = status & CTSQ_MASK;
    if (status & VALID) {
        tx_idle_ctrt = 0;
        if (tx_active)
            ep0_release();
        if (link_setup(configured))
            return;
    }
    if (tx_active && stage == READ_DATA && (BEMPSTS & 1)) {
        BEMPSTS = (u16)~1u;
        if (tx_pos < tx_len)
            send_packet();
        return;
    }
    if (tx_active && (status & CTRT) && stage == READ_STATUS) {
        INTSTS0 = (u16)~CTRT;
        if (tx_pos == tx_len) {
            tx_idle_ctrt = 1;
            DCPCTR = PID_BUF | CCPL;
        } else {
            DCPCTR = PID_STALL;
        }
        ep0_release();
        return;
    }
    if (tx_idle_ctrt && (status & CTRT) && stage == 0) {
        INTSTS0 = (u16)~CTRT;
        tx_idle_ctrt = 0;
    }
    if (pipe_ready) {
        /* Hide the link's pipes from the stock handler. It walks BRDYSTS &
         * BRDYENB, and for a pipe with no transfer of its own it stops the
         * pipe (NAK, BRDYENB bit cleared): a packet arriving during this
         * interrupt made it stop pipe 4. Then every link packet waited for
         * the 1 ms poll, which is too slow for library loads and playback. */
        u16 own = BRDYENB & LINK_PIPE_BITS;

        BRDYENB &= ~LINK_PIPE_BITS;
        if (INTSTS0 & INTENB0 & 0xFF00u)
            usb_function_irq();
        BRDYENB |= own;
    } else if (INTSTS0 & INTENB0 & 0xFF00u) {
        usb_function_irq();
    }
}

/* --- task side --- */

static int xfer(u32 type, unsigned drive, u32 sector, u8 *buf, u32 bytes)
{
    unsigned t;
    int r;
    u32 sr;

    if (!bytes)
        return 0;
    if (type != GET_DRIVES && !drive)
        return -1;              /* a stock file task can wake during unmount */
    for (t = 0; ; t++) {
        sr = irq_save();
        if (!host_ready || lost_host || t == TIMEOUT_MS) {
            irq_restore(sr);
            return -1;
        }
        if (req.state == IDLE)
            break;
        irq_restore(sr);
        delay_ms(1);
    }
    req.type = type;
    req.drive = drive;
    req.sector = sector;
    req.bytes = bytes;
    req.buf = buf;
    req.handle = ++next_handle;
    req.result = -1;
    req.state = PENDING;
    post();
    irq_restore(sr);
    for (t = 0; req.state != DONE && t < TIMEOUT_MS; t++) {
        delay_ms(1);
        sr = irq_save();
        if (host_ready && !lost_host)
            link_poll();
        irq_restore(sr);
    }
    sr = irq_save();
    r = req.state == DONE ? req.result : -1;
    if (req.state != DONE) {
        u16 sel = CFIFOSEL;
        usbb_link_stall[0] = req.state << 28 | header_due << 24 | in_left;
        usbb_link_stall[1] = (u32)BRDYENB << 16 | BRDYSTS;
        cfifo_pipe(IN_PIPE);
        usbb_link_stall[2] = (u32)PIPECTR(IN_PIPE) << 16 | CFIFOCTR;
        cfifo_restore(sel);
        header_due = in_left = 0;               /* stop sending its data */
        usbb_link_timeouts++;
    }
    rx_words = rx_left = rx_bytes = 0;
    req.state = IDLE;
    irq_restore(sr);
    if (r)
        usbb_link_errors++;
    return r;
}

/* Dispatcher cmd 7 (0x0C01D10A): the stock media check, over the link. */
static int media_check(u8 *vol)
{
    unsigned drive = usbb_link_drive;
    if (xfer(NBD_READ, drive, V32(vol, 0x60), check_buf, SECTOR) || check_sector(vol, check_buf) < 0)
        return -1;
    if (xfer(NBD_READ, drive, V32(vol, 0x2C), check_buf, SECTOR) || check_boot(vol, check_buf) == -1)
        return -1;
    if (vol[0x10] == 32) {
        if (xfer(NBD_READ, drive, V32(vol, 0x2C) + *(volatile u16 *)(vol + 0x36), check_buf, SECTOR))
            return -1;
        check_fsinfo(vol, check_buf);
    }
    return 0;
}

int usbb_link_driver(u8 *vol, int cmd, u32 sector, u8 *buf, u32 count)
{
    count &= 0xFFFF;
    switch (cmd) {
    case 1:
        usbb_link_reads++;
        usbb_link_read_sectors += count;
        return xfer(NBD_READ, usbb_link_drive, V32(vol, 0x2C) + sector, buf, count * SECTOR) ? -8 : 0;
    case 2:
        usbb_link_writes++;
        usbb_link_write_sectors += count;
        return xfer(NBD_WRITE, usbb_link_drive, V32(vol, 0x2C) + sector, buf, count * SECTOR) ? -9 : 0;
    case 5:                     /* attach a LUN: there is none */
        return 0;
    case 7:
        if (media_check(vol))
            return -1;
        vol[0x6E] |= 0x80;
        return 0;
    case 8:
        vol[0x6E] &= 0x7F;
        return 0;
    default:
        usbb_link_other = ((u32)cmd << 16) | count;
        return -16;
    }
}

/* FAT branch of the stock detach (0x0C01D028), using the synthetic slot
 * directly since it has no MSC LUN. Keep its drive ID until files are closed. */
static void release_volume(int mounted)
{
    shared_media_reset(0);
    SLOT_STATE[0] = 0;
    if (find_drive(LETTER)) {
        close_drive_files(LETTER);
        fat_lock();
        fat_unmount(VOL0);
        fat_unlock();
        unlink_volume(LETTER);
    }
    if (mounted) {
        drive_unregister(LETTER);
        unmount_notify();
    }
    SLOT_LETTER[0] = 0;
    SLOT_LUN[0] = 0;
    usbb_link_drive = 0;
}

/* The FAT branch of usbh_msc_attach_drive, slot 0, partition start 0. */
static int mount(void)
{
    u8 *vol = VOL0;

    if (find_drive(LETTER))
        return -1;
    SLOT_STATE[0] = 1;
    SLOT_LETTER[0] = LETTER;
    SLOT_LUN[0] = 0;
    USB_LAST_ERR = (u32)-1;
    if (ini_disk_sect(vol, LETTER, (void *)usbb_link_driver, 0, 1, SECTOR))
        return -2;
    V32(vol, 0x2C) = 0;
    V32(vol, 0x74) = 0;
    if (ini_cache(vol, FAT_CACHE0, 0x10084))
        return -3;
    if (ini_blk_cache_dir(vol, DIR_CACHE0, 0x20000, 4, DIR_SECT0))
        return -4;
    if (refresh_cache(vol))
        return -5;
    set_partition(vol, 0);
    if (ct_mount_disk(vol))
        return -6;
    drive_register(LETTER, 3, 0, 0);
    mount_notify();
    return 0;
}

static unsigned list_source(unsigned i)
{
    const u8 *entry = wire_list + 4 + i * DRIVE_BYTES;

    return entry[1] | (unsigned)entry[2] << 8;
}

/* A legacy host uses zero in both reserved bytes. A live host advertises
 * refresh support on that same first query, including when its list is empty. */
static int fetch_drives(void)
{
    unsigned i, count;

    if (xfer(GET_DRIVES, live_list ? LIVE_LIST : 0, 0, wire_list, LIST_BYTES))
        return -1;
    count = wire_list[0];
    if (count > MAX_DRIVES)
        return -1;
    for (i = 0; i < count; i++)
        if (wire_list[4 + i * DRIVE_BYTES] != COMPUTER_DRIVE || !list_source(i))
            return -1;
    live_list = wire_list[1] & LIVE_LIST;
    share_metadata = wire_list[1] & SHARE_METADATA;
    return count;
}

static void poll_shared_media(void)
{
    u32 cursor;
    u8 *packet;

    if (req.state != IDLE || (s32)(C850_TICK_MS - metadata_retry) < 0)
        return;
    metadata_retry = C850_TICK_MS + 500;
    packet = shared_media_prepare(&cursor);
    if (packet && !xfer(EXCHANGE_METADATA, usbb_link_drive, cursor, packet, SHARED_MEDIA_BYTES))
        shared_media_received();
}

static void show_drives(unsigned count)
{
    unsigned i, j, bank = drive_bank ^ 1, next, selected;
    struct drive_row *rows = drive_lists[bank];
    u16 name[NAME_UNITS];
    u32 sr;

    for (i = 0; i < count; i++) {
        const u8 *entry = wire_list + 4 + i * DRIVE_BYTES;
        rows[i].source = list_source(i);
        for (j = 0; j < NAME_UNITS; j++)
            name[j] = (u16)(entry[4 + j * 2] << 8) | entry[5 + j * 2];
        rows[i].len = panel_encode(name, rows[i].name, NAME_UNITS);
        for (j = 0; j < rows[i].len; j++)
            if (rows[i].name[j] < 0x20)
                rows[i].name[j] = '?';
    }
    sr = irq_save();
    if (usbb_link_status == LIST && !lost_host) {
        selected = usbb_link_drives ? drive_lists[drive_bank][cursor].source : 0;
        next = 0;
        for (i = 0; i < count; i++)
            if (rows[i].source == selected)
                next = i;
        drive_bank = bank;
        cursor = next;
        usbb_link_drives = count;
    }
    irq_restore(sr);
}

static void stop_link(void)
{
    u32 sr = irq_save();

    usbb_link_status = EXITING;
    usbb_link_drives = 0;
    if (pipe_ready) {
        BRDYENB &= ~LINK_PIPE_BITS;
        PIPECTR(OUT_PIPE) = 0;
        PIPECTR(IN_PIPE) = 0;
        BRDYSTS = (u16)~LINK_PIPE_BITS;
    }
    if (tx_active)
        ep0_release();
    pipe_ready = host_ready = 0;
    irq_restore(sr);
    usb_task_enter_source();
}

void *usbb_link_poll(int idx)
{
    int count, i;

    usbb_link_polls++;
    switch (usbb_link_status) {
    case SWITCH_VIA_HOST:
        if (USB_MODE == MODE_HOST) {
            usbb_link_status = SWITCHING;
            usb_task_pc_switch();
        }
        break;
    case SWITCHING:
        if (USB_MODE == MODE_FUNCTION)
            usbb_link_status = LIST;
        break;
    case MOUNTING:
        if (!C850_USB_MOUNTED && host_ready && !want_exit && !lost_host) {
            usbb_link_mount_error = mount();
            if (!usbb_link_mount_error) {
                shared_media_reset(share_metadata);
                metadata_retry = C850_TICK_MS;
                usbb_link_status = MOUNTED;
                break;
            }
            if (usbb_link_mount_error != -1)
                release_volume(0);
            mount_error_until = C850_TICK_MS + 2000;
        }
        usbb_link_drive = 0;
        usbb_link_status = LIST;
        break;
    case MOUNTED:
    case DETACHING:
        if (usbb_link_status == MOUNTED && !lost_host && !want_exit && live_list &&
            (s32)(C850_TICK_MS - list_retry) >= 0) {
            count = fetch_drives();
            list_retry = C850_TICK_MS + 1000;
            if (count >= 0) {
                for (i = 0; i < count && list_source(i) != usbb_link_drive; i++)
                    ;
                if (i == count) {
                    reopen_browse = 1;
                    usbb_link_status = DETACHING;
                }
            }
        }
        if (usbb_link_status == DETACHING || lost_host || want_exit) {
            release_volume(1);
            if (live_list) {
                usbb_link_drives = 0;
                cursor = 0;
                list_retry = C850_TICK_MS;
            }
            usbb_link_status = LIST;
        } else if (share_metadata) {
            poll_shared_media();
        }
        break;
    case EXITING:
        if (USB_MODE == MODE_HOST) {
            host_ready = lost_host = want_exit = 0;
            usbb_link_status = OFF;
        }
        break;
    }
    if (usbb_link_status == LIST) {
        if (lost_host) {
            usbb_link_drives = 0;
            live_list = 0;
            list_retry = C850_TICK_MS;
            lost_host = 0;
        }
        if (want_exit) {
            stop_link();
        } else if (host_ready && (!usbb_link_drives || live_list) &&
                   (s32)(C850_TICK_MS - list_retry) >= 0) {
            count = fetch_drives();
            if (count >= 0)
                show_drives(count);
            list_retry = C850_TICK_MS + 1000;
        }
    }
    return lun_get(idx);
}

void usbb_link_enter_source(void)
{
    if (usbb_link_status == OFF)
        usb_task_enter_source();
}

static void start_link(void)
{
    list_retry = C850_TICK_MS;
    live_list = 0;
    share_metadata = 0;
    reopen_browse = 0;
    usbb_link_mount_error = 0;
    if (USB_MODE == MODE_HOST) {
        usbb_link_status = SWITCHING;
        usb_task_pc_switch();
    } else {
        /* Restart enumeration even when the deck was already in stock PC mode. */
        usbb_link_status = SWITCH_VIA_HOST;
        usb_task_enter_source();
    }
    PC_DISPLAY = 0;
    C850_UI_LOCK = 0;
    player_enter_usb();
}

enum { CHORD_IDLE, CHORD_WAIT, CHORD_SINGLE, CHORD_CONSUMED };
enum { PC_KEY = 1, USB_KEY = 2, DISC_KEY = 4, CHORD_KEYS = PC_KEY | USB_KEY };

/* PANEL_SOURCES is the newest panel frame, before the stock debounce
 * (0x0CE6C9F0 counts stable frames). A real key bounces: one empty frame in a
 * held press must not end the gesture, or USB+PC turns into a lone PC press.
 * A key counts as released after RELEASE_MS without it. */
static unsigned debounce_keys(unsigned keys)
{
    unsigned i;

    for (i = 0; i < 2; i++) {
        unsigned bit = 1u << i;

        if (keys & bit) {
            key_seen_ms[i] = C850_TICK_MS;
            held_keys |= bit;
        } else if ((held_keys & bit) &&
                   C850_TICK_MS - key_seen_ms[i] >= RELEASE_MS) {
            held_keys &= ~bit;
        }
    }
    return held_keys;
}

static void source_keys(void)
{
    unsigned sources = PANEL_SOURCES;
    unsigned keys = debounce_keys(sources & CHORD_KEYS);
    int link = usbb_link_status != OFF;

    if (chord_state == CHORD_IDLE && keys) {
        single_key = keys;
        chord_deadline = C850_TICK_MS + CHORD_MS;
        chord_state = CHORD_WAIT;
    }
    if (chord_state == CHORD_WAIT) {
        if ((keys | single_key) == CHORD_KEYS) {
            chord_state = CHORD_CONSUMED;
            if (link)
                want_exit = 1;
            else if (USB_MODE)
                start_link();
        } else if (!keys || (s32)(C850_TICK_MS - chord_deadline) >= 0) {
            chord_state = CHORD_SINGLE;
            if (link) {
                if (single_key == USB_KEY)
                    want_exit = 1;
            } else {
                /* Recreate the stock press edge, including a short tap. */
                C850_KEY_EVENT = 1;
                if (single_key == USB_KEY)
                    C850_K0 |= 1;
                else
                    C850_K2 |= 1;
                return;
            }
        }
    }
    if (chord_state != CHORD_SINGLE || link) {
        C850_K0 &= ~1u;
        C850_K2 &= ~1u;
    } else {
        /* The first key owns the gesture after the chord window closes. */
        C850_K0 = (C850_K0 & ~1u) | ((keys & single_key & USB_KEY) != 0);
        C850_K2 = (C850_K2 & ~1u) | ((keys & single_key & PC_KEY) != 0);
    }
    if (!keys)
        chord_state = CHORD_IDLE;
    if (link) {
        C850_K0 &= ~2u;
        if (sources & DISC_KEY)
            want_exit = 1;
    }
}

static int at_export_root(void)
{
    unsigned i;

    if (C850_SOURCE_INDEX != 2 || C850_NAV_VIEW != C850_NAV_BROWSE ||
        C850_BROWSE_MENU_LEVEL > 1)
        return 0;
    if (C850_DISPLAY_MODE == 6)    /* stock device summary above the categories */
        return 1;
    for (i = 0; i < MATRIX_ROWS; i++) {
        unsigned row = C850_MATRIX_ROW(i);
        if (C850_U8(row) & C850_MATRIX_ROW_CURSOR)
            return C850_U8(row + 1) == C850_ITEM_MENU_CATEGORY;
    }
    return 0;
}

static void link_ui_tick(void)
{
    unsigned enter = PANEL_ENTER;
    unsigned enter_edge = enter && !enter_held;
    unsigned count;
    int next;
    u32 sr;

    enter_held = enter;
    source_keys();
    if (usbb_link_status == MOUNTED) {
        shared_media_tick();
        u32 now = C850_TICK_MS;

        /* Resolve queued Play before a lost reference can clear sync state. */
        usbb_quantized_play_tick(host_ready && !lost_host && !want_exit);
        if (now - phase_local_at >= 10u) {
            u32 bpm, clock, peer;
            u32 reference = usbb_tempo_reference(&peer);

            usbb_tempo_tick(1, reference, peer);
            clock = usbb_phase_sample(&bpm);
            sr = irq_save();
            phase_local = clock;
            phase_local_bpm = bpm;
            phase_local_flags = usbb_tempo_flags();
            phase_local_track = USBB_LOADED_TRACK;
            phase_local_at = now;
            irq_restore(sr);
        }
        /* A stick pulled during playback can leave the stock UI on its
         * now-empty playback screen. Open Browse once the next mount arrives. */
        if (reopen_browse && C850_USB_MOUNTED) {
            reopen_browse = 0;
            C850_K1 |= C850_K1_BROWSE;
        }
        if ((C850_K1 & ~C850_K1_PREV & C850_K1_BACK) && at_export_root()) {
            C850_K1 &= ~C850_K1_BACK;
            usbb_link_status = DETACHING;
        }
        return;
    }
    phase_local = 0;
    phase_local_flags = 0;
    phase_peer = 0;
    tempo_reference = 0;
    usbb_tempo_tick(0, 0, 0);
    usbb_quantized_play_tick(0);
    if (usbb_link_status == OFF)
        return;
    SELECT_KEYS &= ~0x100u;
    C850_K1 &= ~(C850_K1_BACK | C850_K1_BROWSE | C850_K1_INFO | C850_K1_TAG_LIST);
    C850_K2 &= ~(C850_K2_MENU | 8u);
    sr = irq_save();
    count = usbb_link_drives;
    if (usbb_link_status == LIST && count && !want_exit && !lost_host) {
        next = (int)cursor + (s16)(ROTARY - ROTARY_PREV);
        cursor = next < 0 ? 0u : (unsigned)next >= count ? count - 1 : (unsigned)next;
        if (enter_edge && !C850_USB_MOUNTED) {
            usbb_link_drive = drive_lists[drive_bank][cursor].source;
            usbb_link_mount_error = 0;
            usbb_link_status = MOUNTING;
        }
    }
    irq_restore(sr);
    ROTARY_PREV = ROTARY;
}
C850_UI_TICK_HOOK(link_ui_tick);

void usbb_link_display(void)
{
    u8 saved[MATRIX_ROWS][5 + NAME_UNITS];
    static int displayed;
    const char *message;
    unsigned i, j, len, index;
    u32 sr = irq_save();
    const struct drive_row *drives = drive_lists[drive_bank];
    unsigned count = usbb_link_drives, selected = cursor;
    unsigned first = selected < MATRIX_ROWS ? 0 : selected - MATRIX_ROWS + 1;
    int state = usbb_link_status;
    irq_restore(sr);
    int mount_error = usbb_link_mount_error &&
                      (s32)(C850_TICK_MS - mount_error_until) < 0;
    int list = state == LIST && count && !mount_error;

    if (state == OFF || state == MOUNTED) {
        if (displayed)
            C850_U32(0x0C9D1254) = 1;
        displayed = 0;
        display_build_rows();
        return;
    }
    message = state == MOUNTING || state == DETACHING ? "PLEASE WAIT" :
              state == EXITING ? "USB" :
              mount_error ? "CANNOT MOUNT" : "NO DEVICE";
    for (i = 0; i < MATRIX_ROWS; i++) {
        volatile u8 *row = (volatile u8 *)C850_MATRIX_ROW(i);
        for (j = 0; j < sizeof(saved[i]); j++)
            saved[i][j] = row[j];
        row[0] = i + 1;
        row[1] = row[2] = row[3] = 0;
        row[4] = 0;
        index = first + i;
        if (list && index < count) {
            if (index == selected)
                row[0] |= C850_MATRIX_ROW_CURSOR | 4;
            len = drives[index].len;
            for (j = 0; j < len; j++)
                row[5 + j] = drives[index].name[j];
            row[4] = len;
        } else if (!list && i == 1) {
            row[0] |= 0x10;
            for (j = 0; message[j]; j++)
                row[5 + j] = message[j];
            row[4] = j;
        }
    }
    if (!displayed || MATRIX_HEADER[2] != (list ? 1 : 8))
        C850_U32(0x0C9D1254) = 1;
    MATRIX_HEADER[2] = list ? 1 : 8;
    MATRIX_HEADER[3] = 0;
    MATRIX_HEADER[4] = 0;
    MATRIX_HEADER[5] = 0;
    MATRIX_HEADER[6] = list ? count : 0;
    MATRIX_HEADER[7] = 0;
    MATRIX_HEADER[8] = list ? first : 0;
    MATRIX_HEADER[9] = list ? 2 : 0;
    MATRIX_HEADER[10] = list ? 0 : 0x1F;
    MATRIX_HEADER[11] = MATRIX_HEADER[13] = 0;
    displayed = 1;
    display_build_rows();
    for (i = 0; i < MATRIX_ROWS; i++) {
        volatile u8 *row = (volatile u8 *)C850_MATRIX_ROW(i);
        for (j = 0; j < sizeof(saved[i]); j++)
            row[j] = saved[i][j];
    }
}
