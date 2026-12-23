#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "../oxireel.h"

static void args(char *buf, size_t cap) {
    FILE *f = fopen(getenv("OXIREEL_ARGS_LOG"), "r");
    assert(f);
    buf[fread(buf, 1, cap - 1, f)] = 0;
    fclose(f);
}

int main(void) {
    char buf[256], out[256];
    setenv("OXIREEL_BIN", FAKE_OXIREEL, 1);
    char log[] = "/tmp/oxireel-c-test.XXXXXX";
    int fd = mkstemp(log);
    assert(fd >= 0);
    close(fd);
    setenv("OXIREEL_ARGS_LOG", log, 1);

    assert(oxireel_convert("in put;x.mp4", "out $(x).mp4") == 0);
    args(buf, sizeof buf);
    assert(strcmp(buf, "convert\nin put;x.mp4\nout $(x).mp4\n") == 0);

    assert(oxireel_probe("a.wav", out, sizeof out) == 0);
    assert(strstr(out, "\"duration_ms\":1000"));

    assert(oxireel_probe("bad.wav", out, sizeof out) == 2);   /* oxireel exit status */
    assert(oxireel_convert("bad.mp4", "o.mp4") == 2);
    assert(oxireel_probe("a.wav", out, 8) == -1);             /* truncated */
    assert(oxireel_probe("", out, sizeof out) == -1);         /* empty path */
    assert(oxireel_convert(NULL, "o") == -1);

    setenv("OXIREEL_BIN", "/nonexistent/oxireel", 1);
    assert(oxireel_probe("a.wav", out, sizeof out) == -1);    /* spawn failure */
    remove(log);
    puts("ok");
    return 0;
}
