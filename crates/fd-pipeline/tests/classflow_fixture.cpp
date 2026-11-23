// Classes flowing through a program, for the class-flow tests (`tests/classflow.rs`): objects
// stored in members and used later, a base-typed member holding derived objects, a member
// holding unrelated classes, factories, getters, parameters passed down several calls, a
// singleton in a global, an object returned through a hidden slot, an out-parameter, an array
// of base pointers, a `dynamic_cast`, an object on the stack made the singleton, results that
// follow an argument, an object passed on the stack and callbacks called through a table. Built by the test with the host `c++` (`-O2 -g
// -fno-devirtualize -fno-devirtualize-speculatively`, with and without RTTI); the test
// compares the classes the text gives parameters, results and fields with the DWARF.
#define NOINLINE __attribute__((noinline))

struct Shape {
    long tag = 3;
    NOINLINE virtual ~Shape() {}
    NOINLINE virtual long area() const { return tag; }
    NOINLINE virtual long id() const { return 1; }
};

struct Rect : Shape {
    long w = 2, h = 3;
    NOINLINE long area() const override { return w * h + tag; }
    NOINLINE virtual long perimeter() const { return 2 * (w + h); }
};

struct Square : Rect {
    long side = 5;
    NOINLINE long area() const override { return side * side; }
    NOINLINE long perimeter() const override { return 4 * side; }
};

struct Circle : Shape {
    long r = 4;
    NOINLINE long area() const override { return 3 * r * r; }
};

struct Unrelated {
    long u = 7;
    NOINLINE virtual ~Unrelated() {}
    NOINLINE virtual long value() const { return u; }
};

// A polymorphic holder: its members are fields of a class the model knows.
struct Holder {
    Shape *shape = nullptr; // holds a Rect and a Circle: the class Shape
    Rect *rect = nullptr;   // holds only Squares: Square (a class derived from the declared Rect)
    void *any = nullptr;    // holds a Circle and an Unrelated: no class
    Holder *next = nullptr; // holds Holders
    NOINLINE Holder();
    NOINLINE virtual ~Holder() {}
    NOINLINE virtual void set_shape(Shape *s) { shape = s; }
    NOINLINE virtual void set_rect(Rect *r) { rect = r; }
    NOINLINE virtual long use() const { return shape->area() + rect->perimeter(); }
    NOINLINE virtual Shape *get() const { return shape; }
    // A non-virtual accessor: its result is a field of its argument, whatever the caller.
    __attribute__((noipa)) Rect *rect_of() const { return rect; }
};

// A singleton.
static Holder *the_holder;
NOINLINE Holder::Holder() { the_holder = this; }

extern "C" NOINLINE long use_global() { return the_holder->use(); }

// Factories: the result's class from what they construct.
extern "C" NOINLINE Shape *make_shape(long k) {
    if (k & 1) return new Rect;
    return new Circle;
}
extern "C" NOINLINE Rect *make_rect() { return new Square; }

// A parameter passed down three calls.
extern "C" NOINLINE long level3(Rect *s, long k) { return s->perimeter() + k; }
extern "C" NOINLINE long level2(Rect *s, long k) { return level3(s, k + 1) * 2; }
extern "C" NOINLINE long level1(Rect *s, long k) { return level2(s, k) + s->w; }

// A getter's result used later.
extern "C" NOINLINE long through_getter(Holder *h) { return h->get()->id(); }

// A smart pointer returned through a hidden slot (it is not trivially copyable).
struct Ref {
    Shape *p;
    NOINLINE explicit Ref(Shape *s) : p(s) {}
    NOINLINE Ref(const Ref &o) : p(o.p) {}
    NOINLINE ~Ref() { p = nullptr; }
};
extern "C" NOINLINE Ref make_ref(long k) { return Ref(k > 2 ? static_cast<Shape *>(new Square) : new Rect); }
extern "C" NOINLINE long use_ref(long k) {
    Ref r = make_ref(k);
    return r.p->area();
}

// An out-parameter.
extern "C" NOINLINE void fill(Shape **out) { *out = new Circle; }
extern "C" NOINLINE long use_fill() {
    Shape *s;
    fill(&s);
    return s->area() + s->id();
}

// An array of base pointers (its elements have no cell of their own: no class).
struct Scene {
    Shape *items[4] = {};
    long n = 0;
    NOINLINE virtual ~Scene() {}
    NOINLINE virtual void add(Shape *s) {
        if (n < 4) items[n++] = s;
    }
    NOINLINE virtual long total() const {
        long t = 0;
        for (long i = 0; i < n; i++) t += items[i]->area();
        return t;
    }
};

// An object on the stack that makes itself the singleton (Godot's `OS_Windows os;` in main).
struct App {
    long state = 1;
    NOINLINE App();
    NOINLINE virtual ~App() {}
    NOINLINE virtual long run() { return state; }
};
static App *the_app;
NOINLINE App::App() { the_app = this; }
extern "C" NOINLINE long use_app() { return the_app->run(); }

// A function returning its argument, called with unrelated classes: each call's result is its
// argument (`noipa`: the compiler must not see through it).
extern "C" __attribute__((noipa)) Shape *pass(Shape *s) { return s; }
extern "C" NOINLINE long via_pass(long k) {
    Rect *r = new Rect;
    Circle *c = new Circle;
    return pass(r)->area() + static_cast<Rect *>(pass(r))->perimeter() + pass(c)->id() + k;
}
extern "C" NOINLINE long via_accessor(Holder *h) { return h->rect_of()->perimeter(); }

// An object passed on the stack (the seventh integer argument, System V).
extern "C" NOINLINE long seventh(long a, long b, long c, long d, long e, long f, Rect *r) {
    return r->perimeter() + a + b + c + d + e + f;
}

// Callbacks called through a table: their callers are not known, no class.
extern "C" NOINLINE long cb_area(Shape *s) { return s->area(); }
extern "C" NOINLINE long cb_id(Shape *s) { return s->id() + 1; }
long (*volatile callbacks[2])(Shape *) = {cb_area, cb_id};

#ifdef __GXX_RTTI
extern "C" NOINLINE long cast_width(Shape *s) {
    if (Rect *r = dynamic_cast<Rect *>(s)) return r->perimeter();
    return 0;
}
#else
extern "C" NOINLINE long cast_width(Shape *s) { return s->id(); }
#endif

int main(int argc, char **argv) {
    (void)argv;
    Holder *h = new Holder;
    h->next = new Holder;
    h->set_shape(make_shape(argc));
    h->set_shape(new Circle);
    h->set_rect(make_rect());
    h->set_rect(new Square);
    h->any = new Circle;
    if (argc > 2) h->any = new Unrelated;
    long r = h->use() + use_global() + through_getter(h);
    r += level1(make_rect(), argc) + level1(new Rect, 2);
    r += use_ref(argc) + use_fill();
    Scene *scene = new Scene;
    scene->add(new Rect);
    scene->add(new Circle);
    r += scene->total() + cast_width(h->shape) + cast_width(new Square);
    App app;
    r += use_app() + via_pass(argc) + via_accessor(h) + seventh(1, 2, 3, 4, 5, argc, new Square);
    r += callbacks[argc & 1](h->shape);
    delete scene;
    delete h->next;
    delete h;
    return (int)r;
}
