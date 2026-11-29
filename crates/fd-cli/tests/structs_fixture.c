/* Functions of one plain structure that share no field: only the object they receive (a member
 * object of another structure) says they belong together. Built by tests/structs.rs. */
#include <stdlib.h>

struct In { long a, b, c; };
struct Out { long x, y, z; struct In in; };

__attribute__((noinline)) struct In *in_init(struct In *p) { p->a = 1; p->c = 3; return p; }
__attribute__((noinline)) void in_bump(struct In *p) { p->b += 7; }
__attribute__((noinline)) long in_peek(struct In *p) { return p->a; }
__attribute__((noinline)) long out_run(struct Out *o) {
    o->x = 5;
    in_init(&o->in);
    in_bump(&o->in);
    return o->y + in_peek(&o->in);
}

int main(int argc, char **argv) {
    struct Out *o = calloc(1, sizeof *o);
    (void)argv;
    return o ? (int)out_run(o) + argc : 1;
}
