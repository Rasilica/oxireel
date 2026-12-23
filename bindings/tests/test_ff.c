#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "../ff.h"

static void args(char *buf, size_t cap) {
    FILE *f = fopen(getenv("FF_ARGS_LOG"), "r");
    assert(f);
    buf[fread(buf, 1, cap - 1, f)] = 0;
    fclose(f);
}

int main(void) {
    char buf[256], out[256];
    setenv("FF_BIN", FAKE_FF, 1);
    char log[] = "/tmp/ff-c-test.XXXXXX";
    int fd = mkstemp(log);
    assert(fd >= 0);
    close(fd);
    setenv("FF_ARGS_LOG", log, 1);

    assert(ff_convert("in put;x.mp4", "out $(x).mp4") == 0);
    args(buf, sizeof buf);
    assert(strcmp(buf, "convert\nin put;x.mp4\nout $(x).mp4\n") == 0);

    assert(ff_probe("a.wav", out, sizeof out) == 0);
    assert(strstr(out, "\"duration_ms\":1000"));

    assert(ff_probe("bad.wav", out, sizeof out) == 2);   /* ff exit status */
    assert(ff_convert("bad.mp4", "o.mp4") == 2);
    assert(ff_probe("a.wav", out, 8) == -1);             /* truncated */
    assert(ff_probe("", out, sizeof out) == -1);         /* empty path */
    assert(ff_convert(NULL, "o") == -1);

    setenv("FF_BIN", "/nonexistent/ff", 1);
    assert(ff_probe("a.wav", out, sizeof out) == -1);    /* spawn failure */
    remove(log);
    puts("ok");
    return 0;
}
