/* V.22bis at 2400 and 1200 b/s after a level step, a click or a wrecked
   equalizer in data mode: the answerer must be reading clean data again. */
#include "modem/v22bis/v22bis.h"
#include <math.h>
#include <stdio.h>
#include <stdlib.h>

typedef struct { long n; long bad; int retrains; } count_t;
static int ones(void *u) { (void) u; return 1; }
static void put(void *u, int bit) { count_t *c = u; c->n++; c->bad += !bit; }
static void status(void *u, v22bis_status_t s)
{
    ((count_t *) u)->retrains += (s == V22BIS_STATUS_RETRAIN_OCCURRED);
}

/* step_db: level change; click_ms: full-scale click; wreck: spoil the taps. */
static int run(int rate, double step_db, int click_ms, int wreck)
{
    static v22bis_state_t answer, caller;
    count_t a = {0}, c = {0};
    int16_t down[160], up[160];
    double level = 0.5;
    unsigned noise = 77;

    v22bis_init(&caller, true, rate, ones, NULL, put, &c, status, &c);
    v22bis_init(&answer, false, rate, ones, NULL, put, &a, status, &a);
    for (int block = 0; block < 50 * 32; block++)
    {
        v22bis_tx(&caller, up, 160);
        v22bis_tx(&answer, down, 160);
        if (block == 50 * 12)
        {
            level *= pow(10.0, step_db / 20.0);
            for (int i = 0; wreck && i < V22BIS_EQUALIZER_LEN; i++)
                answer.rx.eq_coeff[i].re = answer.rx.eq_coeff[i].im = (i % 3) - 1.0f;
        }
        if (block == 50 * 27)
            a.n = a.bad = 0;
        for (int i = 0; i < 160; i++)
        {
            long since = (block - 50 * 12) * 160L + i;
            noise = noise * 1103515245u + 12345u;
            up[i] = (int16_t) (up[i] * level);
            if (since >= 0 && since < click_ms * 8L)
                up[i] = (noise & 0x10000) ? 24000 : -24000;
        }
        v22bis_rx(&answer, up, 160);
        v22bis_rx(&caller, down, 160);
    }
    int ok = a.n > 1000 && a.bad == 0 && (wreck || a.retrains == 0);
    printf("%s %d b/s, step %+.0f dB, click %d ms%s: %ld bad of %ld, %d retrains\n",
           ok ? "ok  " : "FAIL", rate, step_db, click_ms, wreck ? ", taps wrecked" : "",
           a.bad, a.n, a.retrains);
    return !ok;
}

int main(void)
{
    static const double steps[] = {0, 4, 6, 10, -4, -6, -12};
    int failed = 0;
    for (int rate = 1200; rate <= 2400; rate += 1200)
    {
        for (size_t i = 0; i < sizeof(steps) / sizeof(steps[0]); i++)
            failed += run(rate, steps[i], 0, 0);
        for (int click = 5; click <= 20; click *= 2)
            failed += run(rate, 0, click, 0);
    }
    failed += run(2400, 0, 0, 1);
    return failed != 0;
}
