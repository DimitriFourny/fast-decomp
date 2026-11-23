// Fixture of the project tests (crates/fd-cli/tests/project.rs): a linked list several
// functions share, a structure with floats and an enum, a global, a callback. Compiled -O2 by
// the host cc and stripped by the tests.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

struct node {
    int key;
    int flags;
    struct node *next;
    char name[16];
    double weight;
};

enum mode { MODE_IDLE = 0, MODE_RUN = 1, MODE_STOP = 2 };

struct player {
    int id;
    float x, y;
    enum mode mode;
    struct node *items;
};

int g_counter;

__attribute__((noinline)) int list_sum(struct node *p) {
    int s = 0;
    for (; p; p = p->next) s += p->key;
    return s;
}

__attribute__((noinline)) int list_count(struct node *p) {
    int n = 0;
    for (; p; p = p->next) n += p->flags & 1 ? 2 : 1;
    return n;
}

__attribute__((noinline)) double list_weight(struct node *p) {
    double w = 0;
    for (; p; p = p->next) w += p->weight;
    return w;
}

__attribute__((noinline)) struct node *node_new(int key, const char *name) {
    struct node *n = calloc(1, sizeof *n);
    if (!n) abort();
    n->key = key;
    n->flags = key & 3;
    strncpy(n->name, name, sizeof n->name - 1);
    n->weight = key * 0.5;
    g_counter++;
    return n;
}

__attribute__((noinline)) void player_move(struct player *p, float dx, float dy) {
    if (p->mode == MODE_STOP) return;
    p->x += dx;
    p->y += dy;
    p->mode = MODE_RUN;
}

__attribute__((noinline)) int player_score(struct player *p) {
    return p->id * 10 + list_sum(p->items) + (p->mode == MODE_RUN ? 5 : 0);
}

__attribute__((noinline)) int apply(int (*f)(struct node *), struct node *list) { return f(list) + g_counter; }

int main(int argc, char **argv) {
    struct node *head = NULL;
    for (int i = 1; i < argc; i++) {
        struct node *n = node_new(i, argv[i]);
        n->next = head;
        head = n;
    }
    struct player pl = {argc, 1.0f, 2.0f, MODE_IDLE, head};
    player_move(&pl, 0.5f, -0.5f);
    printf("%d %d %f %d %d\n", list_sum(head), list_count(head), list_weight(head), player_score(&pl),
           apply(list_count, head));
    return 0;
}
