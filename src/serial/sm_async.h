#ifndef SM_ASYNC_H
#define SM_ASYNC_H

#include <stdint.h>
#include <stddef.h>

/* Asynchronous serial framing over a synchronous bit pipe, as used between a
   classic dial-up modem and a DTE:
     start bit (0), 8 data bits LSB first, stop bit (1). Idle line = 1.
   The modem's TX bit callback pulls framed bits from a bit queue; the modem's
   RX bit callback pushes received bits into a deframer that outputs bytes. */

#define SM_BITQ_SIZE 65536            /* must be a power of two */

typedef struct {
    uint8_t bits[SM_BITQ_SIZE];
    uint32_t head;
    uint32_t tail;
    /* Stop bits per character; 0 means 1. Two give a receiver that locked
       onto the wrong bit phase in back-to-back text an idle mark to resync
       on, which some callers' V.23 receivers need and never get otherwise. */
    uint8_t stop_bits;
} sm_bitq_t;

void sm_bitq_init(sm_bitq_t *q);
size_t sm_bitq_count(const sm_bitq_t *q);
/* Push a bit; returns 0 on success, -1 if full. */
int sm_bitq_push(sm_bitq_t *q, int bit);
/* Number of complete bytes (= 10 bits each) waiting. */
size_t sm_bitq_bytes(const sm_bitq_t *q);
/* Frame one byte into the queue (start, 8 data LSB-first, stop).
   Returns 0 on success, -1 if there is no room for 10 bits. */
int sm_bitq_push_byte(sm_bitq_t *q, uint8_t byte);
/* Pop one bit; returns -1 when empty. */
int sm_bitq_pop(sm_bitq_t *q);

#define SM_DEFRAMER_SIZE (512 * 1024)

/* Deframer: consumes a bit stream and assembles bytes. */
typedef struct {
    int state;                        /* 0=idle 1=data 2=stop */
    int nbits;
    int byte;
    int prev;                         /* previous bit, for start edge detect */
    /* Bursts land whole: bm_service hands up everything a 20 ms frame held
       before the drain runs. That is 84 bytes at 33600 bit/s as they are on
       the line, but V.44 can make tens of kilobytes of them (16 KB of
       repeating text crossed in 408 octets). LAPM has acknowledged them all,
       so they must be kept: 4096 was too few for a Conexant HSF's upload. */
    uint8_t out[SM_DEFRAMER_SIZE];
    int out_at;                       /* where what waits begins */
    int out_len;
    uint64_t dropped;                 /* bytes there was no room for */
    uint64_t framing_errors;
    uint64_t bytes_out;
} sm_deframer_t;

void sm_deframer_init(sm_deframer_t *d);
/* Feed one bit; completed bytes accumulate in out[]. */
void sm_deframer_bit(sm_deframer_t *d, int bit);
/* Take up to len bytes out of the deframer; returns count. */
int sm_deframer_take(sm_deframer_t *d, uint8_t *dst, int len);

#endif
