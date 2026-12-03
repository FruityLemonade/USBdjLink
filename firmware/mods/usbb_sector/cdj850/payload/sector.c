/* SPDX-License-Identifier: GPL-2.0-or-later */
#include "c850.h"

/* SH7263 USB function registers, using the CDJ-850 board's offsets. */
#define USB_REG(off) C850_U16(0xfffc1c00u + (off))
#define CFIFO       C850_U8(0xfffc1c10u)
#define CFIFOSEL    USB_REG(0x1e)
#define CFIFOCTR    USB_REG(0x20)
#define INTENB0     USB_REG(0x30)
#define BRDYENB     USB_REG(0x36)
#define BEMPENB     USB_REG(0x3a)
#define INTSTS0     USB_REG(0x40)
#define BRDYSTS     USB_REG(0x46)
#define BEMPSTS     USB_REG(0x4a)
#define USBREQ      USB_REG(0x54)
#define USBVAL      USB_REG(0x56)
#define USBINDX     USB_REG(0x58)
#define USBLENG     USB_REG(0x5a)
#define DCPCTR      USB_REG(0x60)

enum {
    SECTOR_BYTES = 512, EP0_PACKET = 64,
    SECTOR_OUT = 0x5a40, SECTOR_IN = 0x5ac0,
    VALID = 0x0008, CTSQ_MASK = 7, DVSQ_MASK = 0x70, CONFIGURED = 0x30,
    BRDY = 0x0100, BEMP = 0x0400, CTRT = 0x0800,
    READ_DATA = 1, READ_STATUS = 2, WRITE_DATA = 3, WRITE_STATUS = 4,
    FIFO_TX = 0x20, FIFO_CLEAR = 0x4000, FIFO_LEN = 0x0fff,
    PID_BUF = 1, PID_STALL = 2, CCPL = 4,
};

static u8 sector[SECTOR_BYTES];
static unsigned position;
static unsigned active;
static unsigned sector_ready;
static u16 saved_brdy, saved_bemp, saved_inten;

static void clear_ep0_events(void)
{
    BRDYSTS = (u16)~1u;
    BEMPSTS = (u16)~1u;
}

static void release_ep0(void)
{
    clear_ep0_events();
    BRDYENB = (BRDYENB & ~1u) | saved_brdy;
    BEMPENB = (BEMPENB & ~1u) | saved_bemp;
    INTENB0 = (INTENB0 & ~(BRDY | BEMP)) | saved_inten;
    active = 0;
}

static void send_packet(void)
{
    u16 fifo = CFIFOSEL;
    unsigned end = position + EP0_PACKET;
    /* Stock MIDI/HID activity selects other pipes between EP0 interrupts. */
    CFIFOSEL = FIFO_TX;
    while (position < end) {
        CFIFO = sector[position++];
    }
    CFIFOSEL = fifo;
}

static void start_sector(unsigned request)
{
    u16 fifo = CFIFOSEL;
    saved_brdy = BRDYENB & 1;
    saved_bemp = BEMPENB & 1;
    saved_inten = INTENB0 & (BRDY | BEMP);
    active = request;
    position = 0;
    CFIFOSEL = request == SECTOR_IN ? FIFO_TX : 0;
    CFIFOCTR = FIFO_CLEAR;
    CFIFOSEL = fifo;
    clear_ep0_events();

    if (request == SECTOR_IN) {
        BRDYENB &= ~1u;
        BEMPENB |= 1;
        INTENB0 |= BEMP;
        send_packet();
    } else {
        sector_ready = 0;
        BEMPENB &= ~1u;
        BRDYENB |= 1;
        INTENB0 |= BRDY;
    }
    DCPCTR = PID_BUF;
}

void usbb_sector_irq(void)
{
    u16 status = INTSTS0;
    unsigned stage = status & CTSQ_MASK;

    if ((status & DVSQ_MASK) != CONFIGURED || (status & VALID)) {
        if (active) {
            release_ep0();
        }
        if ((status & DVSQ_MASK) != CONFIGURED) {
            sector_ready = 0;
        } else {
            unsigned request = USBREQ;
            if (request == SECTOR_OUT || request == SECTOR_IN) {
                INTSTS0 = (u16)~(CTRT | VALID);
                if (USBVAL != 0 || USBINDX != 0 || USBLENG != SECTOR_BYTES ||
                    (request == SECTOR_IN && !sector_ready)) {
                    DCPCTR = PID_STALL;
                } else {
                    start_sector(request);
                }
                return;
            }
        }
    }

    if (active == SECTOR_OUT && (stage == WRITE_DATA || stage == WRITE_STATUS) &&
        (BRDYSTS & 1)) {
        u16 fifo = CFIFOSEL;
        CFIFOSEL = 0;
        unsigned length = CFIFOCTR & FIFO_LEN;
        if (length != EP0_PACKET || position == SECTOR_BYTES) {
            CFIFOCTR = FIFO_CLEAR;
            CFIFOSEL = fifo;
            DCPCTR = PID_STALL;
            release_ep0();
            return;
        }
        unsigned end = position + length;
        while (position < end) {
            sector[position++] = CFIFO;
        }
        CFIFOSEL = fifo;
        BRDYSTS = (u16)~1u;
        if (stage == WRITE_DATA) {
            return;
        }
    }
    if (active == SECTOR_IN && stage == READ_DATA && (BEMPSTS & 1)) {
        BEMPSTS = (u16)~1u;
        if (position < SECTOR_BYTES) {
            send_packet();
        }
        return;
    }
    if (active && (status & CTRT) && (stage == READ_STATUS || stage == WRITE_STATUS)) {
        INTSTS0 = (u16)~CTRT;
        DCPCTR = position == SECTOR_BYTES ? PID_BUF | CCPL : PID_STALL;
        sector_ready = active == SECTOR_OUT && position == SECTOR_BYTES;
        release_ep0();
        return;
    }

    C850_FN(0x0c10d298, void, (void))();
}
