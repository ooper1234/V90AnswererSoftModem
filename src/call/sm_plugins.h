#ifndef SM_PLUGINS_H
#define SM_PLUGINS_H

#include "serial/sm_async.h"

#include <stdint.h>

/* A call's plugins (scripts/v90_plugins.py, in a process of its own: whatever
   happens in it, the call goes on). Only with V90_PLUGINS set to a folder that
   has any. One message in each packet, its first byte saying what it is:

   to the plugins                        from them
     E event\nname=value\n...              N  no modem there: no sound needed
     A sound, 16-bit 8 kHz                 C  a modem knows this caller
     D bytes for the caller                U  rx tx name: connected
     Y / R  the call is yours / is not     A  sound for the line
                                           D  bytes from the caller
                                           H  hang up */
typedef struct {
    int fd;                         /* -1: there are none */
    int wants_sound;
    int owns_call;                  /* a plugin's modem has the call */
    int connected;
    int hang_up;
    int rx_rate, tx_rate;
    char mode[64];
    int16_t ring[8000];             /* its sound, until the line takes it */
    unsigned head, tail;
    int primed;
    int late;                       /* chunks it did not have ready */
    int lost;                       /* messages it had no room for */
    long tx_credit;                 /* bits owed at tx_rate, times 8000 */
    sm_deframer_t unframe;          /* the serial bits, as bytes again */
} sm_plugins_t;

/* Starts them for a call; NULL when there are none. pppd_path tells where the
   scripts are. */
sm_plugins_t *sm_plugins_start(const char *pppd_path);
void sm_plugins_stop(sm_plugins_t *p);

void sm_plugins_event(sm_plugins_t *p, const char *event, const char *values);

/* One chunk of the call. Returns 1 when a plugin's modem has the call, with
   the line's sound in out. `free` says the caller is nobody's yet; *claimed
   is set in the chunk in which a plugin takes the call. Bytes from the caller
   go to put_bit, framed as a modem's bits are. */
int sm_plugins_audio(sm_plugins_t *p, const int16_t *in, int16_t *out, int n, int free,
                     int *claimed, sm_bitq_t *txbits, void (*put_bit)(void *, int), void *ud);

#endif
