/* The fixture of crates/fd-pipeline/tests/passed_on.rs (built by the test with the host cc):
 * `btreeGetPage(pBt, pgno, ppPage, flags)` of SQLite, whose `flags` only goes on, untouched, to
 * the indirect call `pPager->xGet(...)`. */
#include <stdio.h>
#include <stdlib.h>

struct pager {
    int (*get)(struct pager *, unsigned, void **, int);
    void *pages[8];
};

__attribute__((noipa)) static int pager_get(struct pager *p, unsigned pgno, void **out, int flags) {
    *out = p->pages[pgno & 7];
    return flags * 3 + (int)pgno;
}

__attribute__((noipa)) static int get_page(struct pager *p, unsigned pgno, void **out, int flags) {
    int rc = p->get(p, pgno, out, flags);
    if (rc == 0) {
        p->pages[0] = *out;
    }
    return rc;
}

int main(int argc, char **argv) {
    struct pager p = {pager_get, {0}};
    void *a, *b;
    int r = get_page(&p, (unsigned)argc, &a, argc > 2);
    r += get_page(&p, 2, &b, r & 1);
    printf("%d %p %p %s\n", r, a, b, argv[0]);
    return 0;
}
