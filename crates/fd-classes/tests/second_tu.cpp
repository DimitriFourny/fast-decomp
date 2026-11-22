// A second translation unit of the fixture: a class named like the first one's, in its own
// anonymous namespace (another class, the same RTTI name).
#include <cstdio>
namespace { struct Same { virtual ~Same() { std::puts("same 2"); } virtual int s() { return 21; } }; }
__attribute__((noinline)) void *make_other_same() { return new Same; }
