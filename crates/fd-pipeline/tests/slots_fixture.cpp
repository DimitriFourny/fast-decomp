// One answer per virtual slot (`tests/slots.rs`, INTERFACE.md section 5): the implementations
// of `read` and of `fire` are the same machine code shape (a jump to `helper`), which leaves
// `helper`'s result in the result register. A call site through the slot `read` stores the
// result; no site of `fire` does (the sites are in virtual methods, whose receiver's class the
// first pass knows). Built with the host `c++ -O2 -fno-devirtualize
// -fno-devirtualize-speculatively` and read with MSVC's rule for unread results
// (`Options::compiler`), under which a callee's result left in the register is a result only
// when a caller reads it.
#define NOINLINE __attribute__((noinline))

static volatile long k = 3;
static volatile long last;
extern "C" NOINLINE long helper(long x) { return x * k + 1; }

struct Base {
    long x = 5;
    NOINLINE virtual ~Base() {}
    NOINLINE virtual long read() const { return helper(x); }
    NOINLINE virtual void fire() const { helper(x + 7); }
    NOINLINE virtual long twice() const {
        long r = read();
        last = r;
        return r * 2;
    }
    NOINLINE virtual void go() const {
        fire();
        fire();
    }
};

struct Derived : Base {
    NOINLINE long read() const override { return helper(x + 1); }
    NOINLINE void fire() const override { helper(x + 2); }
};

int main(int argc, char **) {
    Base *b = argc > 1 ? new Derived : new Base;
    long r = b->twice();
    b->go();
    delete b;
    return (int)r;
}
