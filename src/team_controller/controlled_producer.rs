//! Test-only native producer. No production JSON authority or fact constructor.
pub(crate) const SOURCE: &str = r#"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <stdint.h>
#include <arpa/inet.h>

static int exact_read(int fd, void *buffer, size_t size) {
    unsigned char *p = buffer;
    while (size) { ssize_t n = read(fd, p, size); if (n <= 0) return 0; p += n; size -= n; }
    return 1;
}

int main(int argc, char **argv) {
    static char request[1048577] = {0};
    if (argc != 3 || strcmp(argv[1], "--request")) return 2;
    FILE *f = fopen(argv[2], "rb");
    if (!f) return 3;
    size_t n = fread(request, 1, sizeof(request) - 1, f);
    if (ferror(f) || !feof(f)) return 4;
    fclose(f);
    if (!n) return 5;
    const char *nonce = getenv("CONTROLLED_NONCE");
    const char *selector = getenv("CONTROLLED_SELECTOR");
    if (!nonce || !selector) return 7;
    if (!strcmp(request, "{\"scenario\":\"foreign\"}")) nonce = "foreign";
    if (getenv("CONTROLLED_BARRIER")) {
        char release = 0;
        dprintf(196, "{\"protocol\":\"ControlledProducer\",\"nonce\":\"%s\",\"selector\":\"%s\",\"ready\":true}\n", nonce, selector);
        if (read(196, &release, 1) != 1 || release != 'G') return 8;
    }
    if (getenv("CONTROLLED_ADMIT_RUNNING")) {
        static char frozen[1048576], outcome[1048576];
        uint32_t length;
        if (!exact_read(195, &length, 4) || ntohl(length) != n || !exact_read(195, frozen, n) || memcmp(frozen, request, n)) return 9;
        if (!exact_read(195, &length, 4) || ntohl(length) > sizeof(outcome)) return 10;
        size_t size = ntohl(length);
        if (!exact_read(195, outcome, size) || ftruncate(194, 0) || lseek(194, 0, SEEK_SET) < 0) return 11;
        size_t written = 0;
        while (written < size) { ssize_t count = write(194, outcome + written, size - written); if (count <= 0) return 12; written += count; }
        if (fsync(194)) return 13;
    }
    if (!strcmp(request, "{\"scenario\":\"stall\"}")) { for (;;) pause(); }
    if (!strcmp(request, "{\"scenario\":\"large\"}")) {
        char block[4096]; memset(block, 'x', sizeof(block));
        for (int i = 0; i < 512; ++i) if (fwrite(block, 1, sizeof(block), stdout) != sizeof(block)) return 6;
        return 0;
    }
    if (!strcmp(request, "{\"scenario\":\"malformed\"}")) { puts("{broken"); return 0; }
    if (!strcmp(request, "{\"scenario\":\"lost\"}")) return 0;
    usleep(200000);
    printf("{\"protocol\":\"ControlledProducer\",\"nonce\":\"%s\",\"selector\":\"%s\",\"ready\":true}", nonce, selector);
    return 0;
}
"#;
