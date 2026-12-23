/* Header-only POSIX wrapper over the oxireel CLI. Binary: $OXIREEL_BIN (default "oxireel"). No shell is used.
 * Return: 0 ok, >0 exit status of oxireel, -1 spawn/IO/argument failure or output truncated.
 * oxireel's stderr is inherited. */
#ifndef OXIREEL_H
#define OXIREEL_H
#include <errno.h>
#include <spawn.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

static inline int oxireel_run_(const char *cmd, const char *a, const char *b, char *out, size_t cap) {
    if (!a || !*a || (b && !*b)) return -1;
    const char *bin = getenv("OXIREEL_BIN");
    char *argv[] = {(char *)(bin && *bin ? bin : "oxireel"), (char *)cmd, (char *)a, (char *)b, NULL};
    int fds[2], status, rc = 0;
    size_t len = 0;
    posix_spawn_file_actions_t fa;
    pid_t pid;
    if (out && !cap) return -1;
    if (pipe(fds)) return -1;
    if (posix_spawn_file_actions_init(&fa)) {
        close(fds[0]); close(fds[1]); return -1;
    }
    int err = posix_spawn_file_actions_addclose(&fa, fds[0]);
    if (!err) err = posix_spawn_file_actions_adddup2(&fa, fds[1], STDOUT_FILENO);
    if (!err && fds[1] != STDOUT_FILENO) err = posix_spawn_file_actions_addclose(&fa, fds[1]);
    if (!err) err = posix_spawnp(&pid, argv[0], &fa, NULL, argv, environ);
    posix_spawn_file_actions_destroy(&fa);
    close(fds[1]);
    if (err) { close(fds[0]); return -1; }
    for (;;) { /* always drain stdout so oxireel never blocks; overflow marks truncation */
        char sink[256];
        size_t room = out && len < cap - 1 ? cap - 1 - len : 0;
        ssize_t n = read(fds[0], room ? out + len : sink, room ? room : sizeof sink);
        if (n < 0 && errno == EINTR) continue;
        if (n < 0) rc = -1;
        if (n <= 0) break;
        if (room) len += (size_t)n; else if (out) rc = -1;
    }
    close(fds[0]);
    if (out) out[len] = 0;
    while (waitpid(pid, &status, 0) < 0) if (errno != EINTR) return -1;
    if (!WIFEXITED(status)) return -1;
    return WEXITSTATUS(status) ? WEXITSTATUS(status) : rc;
}

static inline int oxireel_convert(const char *input, const char *output) {
    return output ? oxireel_run_("convert", input, output, NULL, 0) : -1;
}

/* Writes the NUL-terminated JSON line into buf. */
static inline int oxireel_probe(const char *input, char *buf, size_t cap) {
    return buf ? oxireel_run_("probe", input, NULL, buf, cap) : -1;
}
#endif
