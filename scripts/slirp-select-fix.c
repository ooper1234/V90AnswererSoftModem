/* SLiRP 1.0.17 casts its -1 timeout sentinel through unsigned int.
 * On 64-bit systems select() receives 4294967295 and fails with EINVAL.
 * Normalize only that sentinel to the intended five-second poll.
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdint.h>
#include <sys/select.h>
int select(int n, fd_set *r, fd_set *w, fd_set *e, struct timeval *t)
{
    static int (*real_select)(int, fd_set *, fd_set *, fd_set *, struct timeval *);
    if (!real_select)
        *(void **) (&real_select) = dlsym(RTLD_NEXT, "select");
    if (t && t->tv_usec == UINT32_MAX) {
        t->tv_sec = 5;
        t->tv_usec = 0;
    }
    return real_select(n, r, w, e, t);
}

/* SLiRP takes its own address from a lookup of this machine's hostname, and
 * offers it to a PPP caller as the far end's address (IPCP). Under Docker's
 * host networking the name resolves to 127.0.1.1, which SLiRP will not offer:
 * the caller is told no far-end address at all (pppd then makes one up,
 * 10.64.64.64, and BinModem shows the far end blank). When the lookup of our
 * own hostname gives only a loopback address, answer with the address this
 * machine's default route sends from (or its first non-loopback IPv4
 * address, or SLIRP_HOST_ADDR if set), which is what SLiRP gets on an
 * ordinary network.
 */
#include <arpa/inet.h>
#include <ifaddrs.h>
#include <net/if.h>
#include <netdb.h>
#include <errno.h>
#include <netinet/in.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>
static int host_address(struct in_addr *out)
{
    const char *want = getenv("SLIRP_HOST_ADDR");
    struct ifaddrs *ifs, *i;
    int found = 0;
    if (want && *want)
        return inet_aton(want, out);
    {
        /* The address the default route would send from: a UDP socket
         * "connected" to a public address sends nothing. */
        struct sockaddr_in to, me;
        socklen_t len = sizeof me;
        int s = socket(AF_INET, SOCK_DGRAM, 0);
        if (s >= 0) {
            memset(&to, 0, sizeof to);
            to.sin_family = AF_INET;
            to.sin_port = htons(53);
            inet_aton("1.1.1.1", &to.sin_addr);
            if (connect(s, (struct sockaddr *) &to, sizeof to) == 0
                && getsockname(s, (struct sockaddr *) &me, &len) == 0
                && me.sin_addr.s_addr != htonl(INADDR_ANY)) {
                *out = me.sin_addr;
                close(s);
                return 1;
            }
            close(s);
        }
    }
    if (getifaddrs(&ifs) != 0)
        return 0;
    for (i = ifs; i && !found; i = i->ifa_next) {
        if (!i->ifa_addr || i->ifa_addr->sa_family != AF_INET || (i->ifa_flags & IFF_LOOPBACK)
            || !(i->ifa_flags & IFF_UP))
            continue;
        *out = ((struct sockaddr_in *) i->ifa_addr)->sin_addr;
        found = 1;
    }
    freeifaddrs(ifs);
    return found;
}
struct hostent *gethostbyname(const char *name)
{
    static struct hostent *(*real_gethostbyname)(const char *);
    static struct in_addr addr;
    static char *list[2];
    static char hname[256];
    static struct hostent he;
    struct hostent *real;
    char self[256];
    if (!real_gethostbyname)
        *(void **) (&real_gethostbyname) = dlsym(RTLD_NEXT, "gethostbyname");
    real = real_gethostbyname(name);
    if (!name || gethostname(self, sizeof self) != 0 || strcmp(name, self) != 0)
        return real;
    if (real && real->h_addrtype == AF_INET && real->h_addr_list[0]
        && (ntohl(((struct in_addr *) real->h_addr_list[0])->s_addr) >> 24) != 127)
        return real;                      /* a real address already */
    if (!host_address(&addr))
        return real;
    strncpy(hname, name, sizeof hname - 1);
    list[0] = (char *) &addr;
    list[1] = NULL;
    he.h_name = hname;
    he.h_aliases = list + 1;
    he.h_addrtype = AF_INET;
    he.h_length = sizeof addr;
    he.h_addr_list = list;
    return &he;
}

/* SLiRP answers telnet on its control address (10.0.2.0), where a caller could
 * have it run any program on this machine as the answerer's own user ("add
 * exec", "shell"). Carrying a call needs none of that: refuse every way it
 * has of starting a program. ppp-slirp.py also locks the prompt itself.
 */
#include <sys/types.h>
pid_t fork(void)
{
    errno = EPERM;
    return -1;
}
int execvp(const char *file, char *const argv[])
{
    (void) file;
    (void) argv;
    errno = EPERM;
    return -1;
}
int execlp(const char *file, const char *arg, ...)
{
    (void) file;
    (void) arg;
    errno = EPERM;
    return -1;
}
