/* Run a Linux test with the pidfd_send_signal flags supported before 6.9. */
#include <errno.h>
#include <seccomp.h>
#include <stdio.h>
#include <unistd.h>

int main(int argc, char **argv) {
    if (argc < 2) {
        fputs("usage: without_group_pidfd command [args...]\n", stderr);
        return 2;
    }
    scmp_filter_ctx filter = seccomp_init(SCMP_ACT_ALLOW);
    if (!filter) return 1;
    int rc = seccomp_rule_add(filter, SCMP_ACT_ERRNO(EINVAL),
                              SCMP_SYS(pidfd_send_signal), 1,
                              SCMP_A3(SCMP_CMP_NE, 0));
    if (rc == 0) rc = seccomp_load(filter);
    seccomp_release(filter);
    if (rc < 0) {
        errno = -rc;
        perror("seccomp");
        return 1;
    }
    execvp(argv[1], argv + 1);
    perror("execvp");
    return 1;
}
