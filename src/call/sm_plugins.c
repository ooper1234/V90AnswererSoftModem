#define _GNU_SOURCE
#include "sm_plugins.h"

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <unistd.h>

#define RATE 8000
#define RING ((unsigned) (sizeof(((sm_plugins_t *) 0)->ring) / sizeof(int16_t)))
/* Its sound is a chunk behind in any case; two more for when it is slow. */
#define PRIME_CHUNKS 3
#define PLUGIN_FD 3

/* Starting Python for every call is not free: look for something first. */
static int any_plugins(const char *folder)
{
    DIR *dir = opendir(folder);
    struct dirent *e;
    int found = 0;

    if (!dir)
        return 0;
    while (!found && (e = readdir(dir)))
    {
        size_t len = strlen(e->d_name);

        if (e->d_name[0] == '.' || strcmp(e->d_name, "examples") == 0)
            continue;
        found = e->d_type == DT_DIR || (len > 4 && strcasecmp(e->d_name + len - 4, ".zip") == 0);
    }
    closedir(dir);
    return found;
}

sm_plugins_t *sm_plugins_start(const char *pppd_path)
{
    const char *folder = getenv("V90_PLUGINS");
    const char *slash = pppd_path ? strrchr(pppd_path, '/') : NULL;
    char script[512];
    sm_plugins_t *p;
    int sv[2];
    pid_t pid;

    if (!folder || !folder[0] || !slash || !any_plugins(folder))
        return NULL;
    snprintf(script, sizeof(script), "%.*s/v90_plugins.py", (int) (slash - pppd_path), pppd_path);
    if (access(script, R_OK) != 0)
        return NULL;
    p = calloc(1, sizeof(*p));
    if (!p)
        return NULL;
    if (socketpair(AF_UNIX, SOCK_SEQPACKET | SOCK_CLOEXEC, 0, sv) < 0)
    {
        free(p);
        return NULL;
    }
    pid = fork();
    if (pid < 0)
    {
        close(sv[0]);
        close(sv[1]);
        free(p);
        return NULL;
    }
    if (pid == 0)
    {
        char fd[16];

        /* Nothing of the call's: a socket held open here would keep the call
           from ending. */
        if (sv[1] == PLUGIN_FD)
            fcntl(PLUGIN_FD, F_SETFD, 0);
        else if (dup2(sv[1], PLUGIN_FD) < 0)
            _exit(127);
        if (syscall(SYS_close_range, PLUGIN_FD + 1, ~0U, 0) != 0)
            for (int i = PLUGIN_FD + 1; i < 1024; i++)
                close(i);
        setsid();
        signal(SIGPIPE, SIG_DFL);
        signal(SIGCHLD, SIG_DFL);
        snprintf(fd, sizeof(fd), "%d", PLUGIN_FD);
        execlp("python3", "python3", script, "call", fd, (char *) NULL);
        _exit(127);
    }
    close(sv[1]);
    p->fd = sv[0];
    fcntl(p->fd, F_SETFL, O_NONBLOCK);
    p->wants_sound = 1;
    sm_deframer_init(&p->unframe);
    return p;
}

void sm_plugins_stop(sm_plugins_t *p)
{
    if (!p)
        return;
    if (p->fd >= 0)
        close(p->fd);
    free(p);
}

static int give(sm_plugins_t *p, char kind, const void *data, size_t len)
{
    unsigned char message[8193];

    if (p->fd < 0 || len >= sizeof(message))
        return -1;
    message[0] = (unsigned char) kind;
    if (len)
        memcpy(message + 1, data, len);
    if (send(p->fd, message, len + 1, MSG_NOSIGNAL) >= 0)
        return 0;
    if (errno == EAGAIN || errno == EWOULDBLOCK)
        p->lost++;
    return -1;
}

void sm_plugins_event(sm_plugins_t *p, const char *event, const char *values)
{
    char text[1024];

    if (!p || p->fd < 0)
        return;
    snprintf(text, sizeof(text), "%s\n%s", event, values);
    if (give(p, 'E', text, strlen(text)) < 0)
    {
        /* Full of sound it is slow to take: give it a moment. */
        struct pollfd pfd = {p->fd, POLLOUT, 0};

        if (poll(&pfd, 1, 100) > 0)
            (void) give(p, 'E', text, strlen(text));
    }
}

/* The plugins are gone, or what they sent makes no sense. */
static void gone(sm_plugins_t *p)
{
    close(p->fd);
    p->fd = -1;
    p->wants_sound = 0;
    if (p->owns_call)
        p->hang_up = 1;
}

static void put_byte(unsigned char byte, void (*put_bit)(void *, int), void *ud)
{
    put_bit(ud, 0);
    for (int i = 0; i < 8; i++)
        put_bit(ud, (byte >> i) & 1);
    put_bit(ud, 1);
}

int sm_plugins_audio(sm_plugins_t *p, const int16_t *in, int16_t *out, int n, int free,
                     int *claimed, sm_bitq_t *txbits, void (*put_bit)(void *, int), void *ud)
{
    unsigned char m[8193];
    ssize_t r;

    *claimed = 0;
    if (!p)
        return 0;
    while (p->fd >= 0 && (r = recv(p->fd, m, sizeof(m) - 1, 0)) >= 0)
    {
        if (r == 0)
        {
            gone(p);
            break;
        }
        m[r] = 0;
        switch (m[0])
        {
        case 'N':
            p->wants_sound = 0;
            break;
        case 'C':
            if (p->owns_call)
                break;
            p->owns_call = *claimed = free;
            snprintf(p->mode, sizeof(p->mode), "%s", (const char *) m + 1);
            (void) give(p, free ? 'Y' : 'R', NULL, 0);
            break;
        case 'U':
        {
            int rx = 0, tx = 0, at = 0;

            if (p->owns_call && sscanf((const char *) m + 1, "%d %d %n", &rx, &tx, &at) >= 2
                && rx > 0 && tx > 0 && tx <= 64000)
            {
                p->connected = 1;
                p->rx_rate = rx;
                p->tx_rate = tx;
                if (at && m[1 + at])
                    snprintf(p->mode, sizeof(p->mode), "%s", (const char *) m + 1 + at);
            }
            break;
        }
        case 'A':
            for (ssize_t k = 1; k + 1 < r && p->owns_call && p->head - p->tail < RING; k += 2)
                p->ring[p->head++ % RING] = (int16_t) (m[k] | m[k + 1] << 8);
            break;
        case 'D':
            for (ssize_t k = 1; k < r && p->owns_call && p->connected; k++)
                put_byte(m[k], put_bit, ud);
            break;
        case 'H':
            if (p->owns_call)
                p->hang_up = 1;
            break;
        default:
            break;
        }
    }
    if (p->fd >= 0 && r < 0 && errno != EAGAIN && errno != EWOULDBLOCK && errno != EINTR)
        gone(p);
    if ((p->owns_call || (p->wants_sound && free)) && p->fd >= 0)
        (void) give(p, 'A', in, (size_t) n * sizeof(*in));
    if (!p->owns_call)
        return 0;

    if (p->connected)
    {
        uint8_t bytes[1024];
        int len;

        /* No faster than the line: what waits stays with PPP, which then
           slows down by itself. */
        for (p->tx_credit += (long) p->tx_rate * n; p->tx_credit >= RATE; p->tx_credit -= RATE)
        {
            int bit = sm_bitq_pop(txbits);

            if (bit < 0)
            {
                p->tx_credit = 0;
                break;
            }
            sm_deframer_bit(&p->unframe, bit);
        }
        while ((len = sm_deframer_take(&p->unframe, bytes, sizeof(bytes))) > 0)
            (void) give(p, 'D', bytes, (size_t) len);
    }
    if (!p->primed && p->head - p->tail >= (unsigned) (PRIME_CHUNKS * n))
        p->primed = 1;
    if (p->primed && p->head - p->tail >= (unsigned) n)
        for (int k = 0; k < n; k++)
            out[k] = p->ring[p->tail++ % RING];
    else
    {
        memset(out, 0, (size_t) n * sizeof(*out));
        p->late += p->primed;
    }
    return 1;
}
