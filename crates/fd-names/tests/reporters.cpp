// Reporter calls for crates/fd-names/tests/reporters.rs: an engine-style error macro that passes
// __FUNCTION__, __FILE__ and __LINE__, an assertion macro that passes __PRETTY_FUNCTION__,
// classes, a template from a "header" (`#line` gives its code another __FILE__), lambdas and
// static helpers inlined into several callers. Built with the host c++ -O2.
#include <cstdio>
#include <cstdlib>
#include <cstring>

extern "C" __attribute__((noinline)) void report_error(const char *function, const char *file, int line,
                                                       const char *message) {
    std::fprintf(stderr, "%s:%d: %s: %s\n", file, line, function, message);
}

extern "C" __attribute__((noinline, noreturn)) void check_failed(const char *expr, const char *file, int line,
                                                                 const char *function) {
    std::fprintf(stderr, "%s:%d: %s: check failed: %s\n", file, line, function, expr);
    std::abort();
}

#define ERR_FAIL_COND_V(cond, ret)                                    \
    do {                                                              \
        if (__builtin_expect(!!(cond), 0)) {                          \
            report_error(__FUNCTION__, __FILE__, __LINE__, #cond);    \
            return ret;                                               \
        }                                                             \
    } while (0)
#define CHECK(cond)                                                               \
    do {                                                                          \
        if (__builtin_expect(!(cond), 0))                                         \
            check_failed(#cond, __FILE__, __LINE__, __PRETTY_FUNCTION__);         \
    } while (0)

#line 1 "engine/container.h"
template <typename T> struct Vec {
    T *data = nullptr;
    int size = 0;
    int capacity = 0;
    int push(T value) {
        ERR_FAIL_COND_V(size < 0, -1);
        if (size == capacity) {
            int grown = capacity ? capacity * 2 : 4;
            T *bigger = static_cast<T *>(std::realloc(data, sizeof(T) * grown));
            ERR_FAIL_COND_V(bigger == nullptr, -1);
            data = bigger;
            capacity = grown;
        }
        data[size++] = value;
        return size;
    }
    T get(int i) const {
        CHECK(i >= 0 && i < size);
        return data[i];
    }
};

#line 40 "engine/widget.cpp"
struct Widget {
    int width = 0, height = 0;
    Vec<int> sizes;
    virtual ~Widget() {}
    virtual int resize(int w, int h);
    virtual int area() const;
};

__attribute__((noinline)) int Widget::resize(int w, int h) {
    ERR_FAIL_COND_V(w < 0, -1);
    ERR_FAIL_COND_V(h < 0, -1);
    width = w;
    height = h;
    return sizes.push(w * h);
}

__attribute__((noinline)) int Widget::area() const {
    CHECK(width >= 0);
    CHECK(height >= 0);
    return width * height;
}

struct Label : Widget {
    const char *text = "";
    int resize(int w, int h) override;
    __attribute__((noinline)) int set_text(const char *t);
};

__attribute__((noinline)) int Label::resize(int w, int h) {
    ERR_FAIL_COND_V(w < 8, -1);
    return Widget::resize(w, h);
}

__attribute__((noinline)) int Label::set_text(const char *t) {
    ERR_FAIL_COND_V(t == nullptr, -1);
    text = t;
    return static_cast<int>(std::strlen(t));
}

// A static helper inlined into its two callers: its name is carried by both, so it names
// neither; each caller has its own unique name too.
static inline int clamp_index(int i, int n) {
    ERR_FAIL_COND_V(n <= 0, 0);
    return i < 0 ? 0 : (i >= n ? n - 1 : i);
}

__attribute__((noinline)) int pick_first(const int *v, int n, int i) {
    ERR_FAIL_COND_V(v == nullptr, -1);
    return v[clamp_index(i, n)];
}

__attribute__((noinline)) int pick_last(const int *v, int n, int i) {
    ERR_FAIL_COND_V(v == nullptr, -1);
    return v[n - 1 - clamp_index(i, n)];
}

__attribute__((noinline)) int parse_number(const char *s) {
    ERR_FAIL_COND_V(s == nullptr, 0);
    ERR_FAIL_COND_V(*s == 0, 0);
    int value = 0;
    for (; *s >= '0' && *s <= '9'; s++) {
        value = value * 10 + (*s - '0');
    }
    return value;
}

__attribute__((noinline)) double average(Vec<double> &v) {
    double sum = 0;
    for (int i = 0; i < v.size; i++) {
        sum += v.get(i);
    }
    CHECK(v.size > 0);
    return sum / v.size;
}

__attribute__((noinline)) int count_if_positive(const int *v, int n) {
    auto positive = [](int x) {
        CHECK(x != -2147483647 - 1);
        return x > 0;
    };
    int count = 0;
    for (int i = 0; i < n; i++) {
        count += positive(v[i]);
    }
    return count;
}

int main(int argc, char **argv) {
    Label label;
    Widget *w = argc > 5 ? static_cast<Widget *>(&label) : new Widget;
    int r = w->resize(argc * 10, argc * 20) + w->area();
    r += label.set_text(argc > 1 ? argv[1] : "label");
    int values[4] = {argc, 2, 3, 4};
    r += pick_first(values, 4, argc) + pick_last(values, 4, argc);
    r += parse_number(argc > 2 ? argv[2] : "17");
    Vec<double> doubles;
    doubles.push(1.5);
    doubles.push(argc);
    r += static_cast<int>(average(doubles));
    r += count_if_positive(values, 4);
    std::printf("%d\n", r);
    return 0;
}
