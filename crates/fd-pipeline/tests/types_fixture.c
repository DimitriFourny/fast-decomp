/* Functions over structures for tests/types.rs: leaves (no calls), loops bounded by a count. */
#include <stddef.h>

struct node { int key; int flags; struct node *next; char name[16]; double w; };
struct pair { long a; int b; short c; unsigned char d; };

__attribute__((noinline)) long sum_list(struct node *p, long n) {
    long s = 0;
    while (p && n-- > 0) { s += p->key; s ^= p->flags; p = p->next; }
    return s;
}
__attribute__((noinline)) void bump(struct node *p, long n) {
    while (p && n-- > 0) { p->key += 1; p->w = p->w * 2 + p->key; p = p->next; }
}
__attribute__((noinline)) long pair_mix(struct pair *q, long k) {
    q->a += k; q->b = (int)(q->a >> 3); q->c = (short)q->b; q->d ^= 0x5a;
    return q->a + q->b + q->c + q->d;
}
__attribute__((noinline)) long pairs_sum(struct pair *q, long n) {
    long s = 0;
    for (long i = 0; i < n && i < 8; i++) s += q[i].a + q[i].d;
    return s;
}
__attribute__((noinline)) long chain(struct node *p) {
    if (!p || !p->next) return -1;
    return p->next->key + (p->next->next ? p->next->next->flags : 0);
}
__attribute__((noinline)) struct node *find_key(struct node *p, long key, long n) {
    while (p && n-- > 0) { if (p->key == key) return p; p = p->next; }
    return NULL;
}
__attribute__((noinline)) long bytes(unsigned char *b) { return b[0] | b[1] << 8 | b[2] << 16; }
__attribute__((noinline)) void link_after(struct node *a, struct node *b) {
    if (a && b) { b->next = a->next; a->next = b; a->flags |= 4; }
}

int main(int argc, char **argv) {
    (void)argv;
    struct node n = { argc, 0, NULL, "x", 1.0 };
    struct pair q = { argc, 0, 0, 0 };
    link_after(&n, NULL);
    return (int)(sum_list(&n, 4) + pair_mix(&q, 3) + pairs_sum(&q, 1) + chain(&n) + bytes((unsigned char *)&q)
                 + (find_key(&n, 1, 2) != NULL));
}
