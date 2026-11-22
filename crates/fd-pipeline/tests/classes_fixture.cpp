// Classes for the class-layout and virtual-call tests (`tests/classes.rs`): single and multiple
// inheritance, overrides, virtual calls through `this`, a base pointer and a secondary base, a
// call on a freshly constructed object, constructors and destructors. Built by the test with the
// host `c++` (`-O2 -fno-devirtualize -fno-devirtualize-speculatively`, with and without RTTI).
#define NOINLINE __attribute__((noinline))

struct Base {
    long a;
    int b;
    NOINLINE Base() : a(1), b(2) {}
    NOINLINE virtual ~Base() {}
    NOINLINE virtual long get(long x) const { return a + x * b; }
    NOINLINE virtual void put(long v) { a = v; }
};

struct Derived : Base {
    long c;
    double d;
    NOINLINE Derived() : c(3), d(0.5) {}
    NOINLINE ~Derived() override { c = 0; }
    NOINLINE long get(long x) const override { return c + x + a; }
    // A virtual call through `this`, and fields of the class and of its base.
    NOINLINE void put(long v) override {
        c = v + b;
        d = d * 2;
        a = this->get(v);
    }
};

struct Other {
    long x;
    NOINLINE Other() : x(7) {}
    NOINLINE virtual ~Other() {}
    NOINLINE virtual long other(long v) { return v + x; }
};

struct Multi : Derived, Other {
    long m;
    NOINLINE Multi() : m(9) {}
    NOINLINE long other(long v) override { return v * m + c; }
};

// Constructed inline (its constructor is not a function of its own).
struct Leaf : Base {
    long e = 5;
    NOINLINE long get(long x) const override { return e + x; }
};

// A virtual call through a base pointer (the receiver's class is not known from the code).
extern "C" NOINLINE long call_get(Base *p, long v) { return p->get(v) + p->a; }

// Through a secondary base.
extern "C" NOINLINE long call_other(Multi *p, long v) {
    Other *o = p;
    return o->other(v);
}

// A virtual call on an object whose vtable pointer this function stores (an inlined
// constructor): its dynamic type is proven.
extern "C" NOINLINE long fresh(long v) {
    Base *d = new Leaf;
    return d->get(v);
}

extern "C" NOINLINE void destroy(Base *p) { delete p; }

int main(int argc, char **argv) {
    (void)argv;
    Base *b = argc > 3 ? static_cast<Base *>(new Multi) : new Derived;
    b->put(argc);
    long r = call_get(b, argc) + fresh(argc);
    if (argc > 5) r += call_other(static_cast<Multi *>(b), argc);
    destroy(b);
    return (int)r;
}
