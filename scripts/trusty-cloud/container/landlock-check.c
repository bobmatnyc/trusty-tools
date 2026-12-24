/*
 * #14140: landlock-check — the trusty-cloud node's start gate.
 *
 * Why: tcode's bash sandbox needs Landlock ABI 3 or newer
 * (crates/trusty-code/src/tools/bash/sandbox/linux.rs, the ABI::V3
 * HardRequirement ruleset). That probe runs per command and is not a tcode
 * subcommand, so the container checks the ABI itself before it starts tcode.
 * What: calls landlock_create_ruleset(NULL, 0, LANDLOCK_CREATE_RULESET_VERSION)
 * and prints exactly one line to stderr (stdout is the JSON-RPC channel of
 * `tcode serve --stdio`):
 *   landlock: abi=<n> ok
 *   landlock: abi=<n|unavailable> REFUSED (need >= 3)
 * with " (fake)" appended when the test hook is set. Exit 0 on ok, 78
 * (EX_CONFIG) on refusal. Fail closed: any negative return (ENOSYS: no
 * Landlock; EPERM: a seccomp profile blocked syscall 444; EOPNOTSUPP: Landlock
 * disabled at boot) is a refusal.
 * Test hook (TEST ONLY): TRUSTY_CLOUD_FAKE_LANDLOCK_ABI=<n> reports
 * min(n, real ABI). The syscall still runs, so the hook can only lower the
 * ABI, never raise one: with no real Landlock, or a real ABI below 3, the
 * check refuses whatever n says. A value that is not a decimal 1..999 is a
 * refusal.
 * Test: scripts/trusty-cloud/container/gate.sh steps (b) and (c).
 */
#define _GNU_SOURCE
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <unistd.h>

#ifndef __NR_landlock_create_ruleset
#define __NR_landlock_create_ruleset 444
#endif
#if defined(__x86_64__) && __NR_landlock_create_ruleset != 444
#error "landlock_create_ruleset must be syscall 444 on x86_64"
#endif

#define LANDLOCK_CREATE_RULESET_VERSION (1U << 0)
#define MIN_ABI 3L
#define EXIT_REFUSED 78
#define FAKE_ENV "TRUSTY_CLOUD_FAKE_LANDLOCK_ABI"

/* The kernel's ABI version, or -1 when the call fails for any reason. */
static long real_abi(void)
{
    long r = syscall(__NR_landlock_create_ruleset, NULL, (size_t)0,
                     (unsigned int)LANDLOCK_CREATE_RULESET_VERSION);
    return r > 0 ? r : -1;
}

/* The fake ABI as 1..999, or -1 when `s` is not a plain decimal in range. */
static long parse_fake(const char *s)
{
    char *end = NULL;
    long v;
    if (s[0] < '0' || s[0] > '9')
        return -1;
    errno = 0;
    v = strtol(s, &end, 10);
    if (errno != 0 || end == s || *end != '\0' || v < 1 || v > 999)
        return -1;
    return v;
}

int main(void)
{
    const char *fake_raw = getenv(FAKE_ENV);
    const char *tag = fake_raw != NULL ? " (fake)" : "";
    long abi = real_abi();

    if (fake_raw != NULL && abi > 0) {
        long fake = parse_fake(fake_raw);
        /* The hook may only lower the real ABI. */
        abi = fake < 0 ? -1 : (fake < abi ? fake : abi);
    }
    if (abi >= MIN_ABI) {
        fprintf(stderr, "landlock: abi=%ld ok%s\n", abi, tag);
        return 0;
    }
    if (abi > 0)
        fprintf(stderr, "landlock: abi=%ld REFUSED (need >= %ld)%s\n", abi,
                MIN_ABI, tag);
    else
        fprintf(stderr, "landlock: abi=unavailable REFUSED (need >= %ld)%s\n",
                MIN_ABI, tag);
    return EXIT_REFUSED;
}
