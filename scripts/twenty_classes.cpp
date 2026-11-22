// About twenty polymorphic classes in a game-object shape, for measuring the class layouts that
// fast-decomp writes into types.h against DWARF (scripts/class_layouts.py). Build with
//   c++ -g -O2 -fno-devirtualize -fno-devirtualize-speculatively twenty_classes.cpp
// (also plain -O2, and -fno-rtti). Every virtual method is NOINLINE and reads/writes most fields
// through `this`; main() builds objects with `new`, calls through base pointers and deletes them.
#include <cstdint>
#include <cstdio>
#include <cstring>

#define NOINLINE __attribute__((noinline))

struct Vec3 {
    float x, y, z;
};

// ---- root ---------------------------------------------------------------------------------
struct Object {
    int id;
    unsigned flags;
    const char *name;
    double createdAt;
    NOINLINE Object(int i) : id(i), flags(1), name("object"), createdAt(i * 0.5) {}
    NOINLINE virtual ~Object() { flags = 0; }
    NOINLINE virtual void update(double dt) {
        createdAt += dt;
        flags |= 2;
    }
    NOINLINE virtual long describe() const { return id + (long)flags + (name ? name[0] : 0); }
    NOINLINE virtual int kind() const { return 0; }
};

// ---- scene graph chain --------------------------------------------------------------------
struct Node : Object {
    Node *parent;
    Node *next;
    int depth;
    bool visible;
    bool dirty;
    NOINLINE Node(int i) : Object(i), parent(nullptr), next(nullptr), depth(0), visible(true), dirty(false) {}
    NOINLINE ~Node() override { parent = nullptr; next = nullptr; }
    NOINLINE void update(double dt) override {
        Object::update(dt);
        depth = parent ? parent->depth + 1 : 0;
        if (dirty) visible = !visible;
        dirty = false;
    }
    NOINLINE long describe() const override { return Object::describe() + depth + visible + dirty; }
    NOINLINE int kind() const override { return 1; }
    NOINLINE virtual void attach(Node *p) {
        parent = p;
        dirty = true;
        depth = p->depth + 1;
    }
};

struct Spatial : Node {
    Vec3 position;
    float rotation;
    Vec3 scale;
    NOINLINE Spatial(int i) : Node(i), position{0, 0, 0}, rotation(0), scale{1, 1, 1} {}
    NOINLINE ~Spatial() override { rotation = 0; }
    NOINLINE void update(double dt) override {
        Node::update(dt);
        position.x += (float)dt * scale.x;
        position.y += (float)dt * scale.y;
        position.z += (float)dt * scale.z;
        rotation += 0.1f;
    }
    NOINLINE long describe() const override { return Node::describe() + (long)(position.x + position.y + rotation); }
    NOINLINE int kind() const override { return 2; }
    NOINLINE virtual void moveTo(float x, float y, float z) {
        position.x = x;
        position.y = y;
        position.z = z;
        dirty = true;
    }
};

struct Entity : Spatial {
    int health;
    int maxHealth;
    float speed;
    uint8_t team;
    NOINLINE Entity(int i) : Spatial(i), health(100), maxHealth(100), speed(1.5f), team((uint8_t)i) {}
    NOINLINE ~Entity() override { health = 0; }
    NOINLINE void update(double dt) override {
        Spatial::update(dt);
        if (health < maxHealth) health += 1;
        speed *= 0.99f;
        position.x += speed;
    }
    NOINLINE long describe() const override { return Spatial::describe() + health + maxHealth + team; }
    NOINLINE int kind() const override { return 3; }
    NOINLINE virtual void damage(int amount) {
        health -= amount;
        if (health < 0) health = 0;
        flags |= 4;
    }
};

struct Actor : Entity {
    double mass;
    Entity *target;
    short ammo[4];
    NOINLINE Actor(int i) : Entity(i), mass(70.0), target(nullptr), ammo{10, 20, 30, 40} {}
    NOINLINE ~Actor() override { target = nullptr; }
    NOINLINE void update(double dt) override {
        Entity::update(dt);
        if (target) target->damage(ammo[0] > 0 ? 1 : 0);
        if (ammo[0] > 0) ammo[0]--;
        mass += dt;
    }
    NOINLINE long describe() const override { return Entity::describe() + (long)mass + ammo[0] + ammo[3]; }
    NOINLINE int kind() const override { return 4; }
    NOINLINE virtual void aimAt(Entity *e) {
        target = e;
        ammo[1] += 1;
    }
};

// ---- interfaces (secondary bases) ---------------------------------------------------------
struct IInputListener {
    int listenerPriority;
    NOINLINE IInputListener() : listenerPriority(5) {}
    NOINLINE virtual ~IInputListener() {}
    NOINLINE virtual void onKey(int key) { listenerPriority = key; }
};

struct IClickable {
    int clickRadius;
    bool clickEnabled;
    NOINLINE IClickable() : clickRadius(3), clickEnabled(true) {}
    NOINLINE virtual ~IClickable() {}
    NOINLINE virtual bool onClick(int x, int y) { return clickEnabled && x * x + y * y < clickRadius * clickRadius; }
};

struct Player : Actor, IInputListener {
    char nameBuf[16];
    int score;
    float aim;
    NOINLINE Player(int i) : Actor(i), score(0), aim(0.25f) { std::memset(nameBuf, 'p', sizeof nameBuf - 1), nameBuf[15] = 0; }
    NOINLINE ~Player() override { score = -1; }
    NOINLINE void update(double dt) override {
        Actor::update(dt);
        score += health / 10;
        aim += (float)dt;
        nameBuf[0] = (char)('A' + score % 26);
    }
    NOINLINE long describe() const override { return Actor::describe() + score + (long)aim + nameBuf[0]; }
    NOINLINE int kind() const override { return 5; }
    NOINLINE void onKey(int key) override {
        listenerPriority = key & 7;
        if (key == 32) ammo[2]--;
        score += key;
        aim = -aim;
    }
};

struct Enemy : Actor {
    int aiState;
    float aggro;
    Player *seen;
    NOINLINE Enemy(int i) : Actor(i), aiState(0), aggro(0.0f), seen(nullptr) {}
    NOINLINE ~Enemy() override { seen = nullptr; }
    NOINLINE void update(double dt) override {
        Actor::update(dt);
        if (seen) {
            aggro += (float)dt;
            aiState = 2;
            seen->score -= 1;
        } else {
            aggro *= 0.5f;
            aiState = 1;
        }
    }
    NOINLINE long describe() const override { return Actor::describe() + aiState + (long)aggro; }
    NOINLINE int kind() const override { return 6; }
    NOINLINE virtual void spot(Player *p) {
        seen = p;
        aiState = 3;
        target = p;
    }
};

struct Boss : Enemy {
    int phase;
    double rage;
    bool enraged;
    NOINLINE Boss(int i) : Enemy(i), phase(1), rage(0.0), enraged(false) { maxHealth = 1000; health = 1000; }
    NOINLINE ~Boss() override { phase = 0; }
    NOINLINE void update(double dt) override {
        Enemy::update(dt);
        rage += dt * phase;
        if (rage > 10.0 && !enraged) {
            enraged = true;
            phase++;
        }
    }
    NOINLINE long describe() const override { return Enemy::describe() + phase + (long)rage + enraged; }
    NOINLINE int kind() const override { return 7; }
    NOINLINE void damage(int amount) override {
        Entity::damage(enraged ? amount / 2 : amount);
        rage += amount;
    }
};

// ---- UI chain ------------------------------------------------------------------------------
struct Widget : Node {
    int x, y, w, h;
    uint32_t color;
    Widget *focusNext;
    NOINLINE Widget(int i) : Node(i), x(i), y(i * 2), w(100), h(20), color(0xff00ff00u), focusNext(nullptr) {}
    NOINLINE ~Widget() override { focusNext = nullptr; }
    NOINLINE void update(double dt) override {
        Node::update(dt);
        if (w < 10) w = 10;
        color = (color << 1) | (color >> 31);
        x += (int)dt;
    }
    NOINLINE long describe() const override { return Node::describe() + x + y + w * h + (long)color; }
    NOINLINE int kind() const override { return 10; }
    NOINLINE virtual void layout(int px, int py) {
        x = px;
        y = py;
        h = w / 4;
        if (focusNext) focusNext->layout(px, py + h);
    }
};

struct Button : Widget, IClickable {
    const char *label;
    bool pressed;
    int clicks;
    NOINLINE Button(int i) : Widget(i), label("ok"), pressed(false), clicks(0) {}
    NOINLINE ~Button() override { label = nullptr; }
    NOINLINE void update(double dt) override {
        Widget::update(dt);
        if (pressed) clicks++;
        pressed = false;
    }
    NOINLINE long describe() const override { return Widget::describe() + clicks + pressed + (label ? label[0] : 0); }
    NOINLINE int kind() const override { return 11; }
    NOINLINE bool onClick(int cx, int cy) override {
        bool hit = cx >= x && cx < x + w && cy >= y && cy < y + h && clickEnabled;
        if (hit) {
            pressed = true;
            clickRadius++;
        }
        return hit;
    }
};

struct Label : Widget {
    char text[24];
    float fontSize;
    NOINLINE Label(int i) : Widget(i), fontSize(12.0f) { std::snprintf(text, sizeof text, "label%d", i); }
    NOINLINE ~Label() override { text[0] = 0; }
    NOINLINE void update(double dt) override {
        Widget::update(dt);
        fontSize += (float)dt * 0.1f;
        w = (int)(std::strlen(text) * fontSize);
    }
    NOINLINE long describe() const override { return Widget::describe() + text[0] + text[1] + (long)fontSize; }
    NOINLINE int kind() const override { return 12; }
};

struct Panel : Widget {
    Widget *children[4];
    int count;
    NOINLINE Panel(int i) : Widget(i), children{}, count(0) {}
    NOINLINE ~Panel() override {
        for (int k = 0; k < count; k++) children[k] = nullptr;
        count = 0;
    }
    NOINLINE void update(double dt) override {
        Widget::update(dt);
        for (int k = 0; k < count; k++) children[k]->update(dt);
    }
    NOINLINE long describe() const override {
        long s = Widget::describe();
        for (int k = 0; k < count; k++) s += children[k]->describe();
        return s + count;
    }
    NOINLINE int kind() const override { return 13; }
    NOINLINE virtual void add(Widget *c) {
        if (count < 4) children[count++] = c;
        c->attach(this);
    }
    NOINLINE void layout(int px, int py) override {
        Widget::layout(px, py);
        int cy = py;
        for (int k = 0; k < count; k++) {
            children[k]->layout(px + 4, cy);
            cy += children[k]->h;
        }
        h = cy - py;
    }
};

// ---- components ----------------------------------------------------------------------------
struct Component : Object {
    Entity *owner;
    bool enabled;
    NOINLINE Component(int i) : Object(i), owner(nullptr), enabled(true) {}
    NOINLINE ~Component() override { owner = nullptr; }
    NOINLINE void update(double dt) override {
        Object::update(dt);
        if (owner && owner->health == 0) enabled = false;
    }
    NOINLINE int kind() const override { return 20; }
    NOINLINE virtual void bind(Entity *e) {
        owner = e;
        enabled = e != nullptr;
    }
};

struct RigidBody : Component {
    Vec3 velocity;
    float drag;
    double invMass;
    NOINLINE RigidBody(int i) : Component(i), velocity{0, 0, 0}, drag(0.1f), invMass(1.0) {}
    NOINLINE ~RigidBody() override { invMass = 0; }
    NOINLINE void update(double dt) override {
        Component::update(dt);
        if (!enabled) return;
        velocity.y -= (float)(9.8 * dt * invMass);
        velocity.x *= 1.0f - drag;
        velocity.z *= 1.0f - drag;
        if (owner) owner->moveTo(owner->position.x + velocity.x, owner->position.y + velocity.y, owner->position.z + velocity.z);
    }
    NOINLINE long describe() const override { return Component::describe() + (long)(velocity.x + velocity.y + velocity.z + drag + invMass); }
    NOINLINE int kind() const override { return 21; }
};

struct Collider : Component {
    float radius;
    int layer;
    NOINLINE Collider(int i) : Component(i), radius(0.5f), layer(i & 3) {}
    NOINLINE ~Collider() override { layer = -1; }
    NOINLINE long describe() const override { return Component::describe() + (long)radius + layer; }
    NOINLINE int kind() const override { return 22; }
    NOINLINE virtual bool hits(const Collider *o) const {
        if (layer != o->layer) return false;
        return radius + o->radius > 1.0f;
    }
};

struct BoxCollider : Collider {
    Vec3 halfExtents;
    NOINLINE BoxCollider(int i) : Collider(i), halfExtents{1, 2, 3} {}
    NOINLINE ~BoxCollider() override { halfExtents.x = 0; }
    NOINLINE long describe() const override { return Collider::describe() + (long)(halfExtents.x * halfExtents.y * halfExtents.z); }
    NOINLINE int kind() const override { return 23; }
    NOINLINE bool hits(const Collider *o) const override {
        if (layer != o->layer) return false;
        return halfExtents.x + halfExtents.y + halfExtents.z + o->radius > radius;
    }
};

struct AudioSource : Component {
    float volume;
    float pitch;
    int clipId;
    bool loop;
    NOINLINE AudioSource(int i) : Component(i), volume(1.0f), pitch(1.0f), clipId(i), loop(false) {}
    NOINLINE ~AudioSource() override { clipId = 0; }
    NOINLINE void update(double dt) override {
        Component::update(dt);
        volume *= loop ? 1.0f : 0.95f;
        pitch += (float)dt * 0.01f;
        if (volume < 0.01f) clipId = -1;
    }
    NOINLINE long describe() const override { return Component::describe() + clipId + loop + (long)(volume * 100 + pitch); }
    NOINLINE int kind() const override { return 24; }
};

// ---- more spatial leaves -------------------------------------------------------------------
struct Camera : Spatial {
    float fov;
    float nearZ, farZ;
    int viewport[4];
    NOINLINE Camera(int i) : Spatial(i), fov(60.0f), nearZ(0.1f), farZ(1000.0f), viewport{0, 0, 640, 480} {}
    NOINLINE ~Camera() override { fov = 0; }
    NOINLINE void update(double dt) override {
        Spatial::update(dt);
        if (fov > 90.0f) fov = 90.0f;
        viewport[2] = (int)(viewport[3] * 4 / 3);
        farZ = nearZ * 10000.0f;
    }
    NOINLINE long describe() const override { return Spatial::describe() + (long)fov + viewport[0] + viewport[2] + (long)farZ; }
    NOINLINE int kind() const override { return 30; }
};

struct Light : Spatial {
    float color[3];
    float intensity;
    int lightKind;
    NOINLINE Light(int i) : Spatial(i), color{1, 1, 1}, intensity(2.0f), lightKind(i % 3) {}
    NOINLINE ~Light() override { intensity = 0; }
    NOINLINE void update(double dt) override {
        Spatial::update(dt);
        intensity *= lightKind == 2 ? 0.9f : 1.0f;
        color[0] = color[1] * (float)dt;
        color[2] += 0.01f;
    }
    NOINLINE long describe() const override { return Spatial::describe() + (long)(intensity + color[0] + color[2]) + lightKind; }
    NOINLINE int kind() const override { return 31; }
};

// ---- driver ---------------------------------------------------------------------------------
NOINLINE Object *make(int which, int i) {
    switch (which % 15) {
    case 0: return new Player(i);
    case 1: return new Enemy(i);
    case 2: return new Boss(i);
    case 3: return new Button(i);
    case 4: return new Label(i);
    case 5: return new Panel(i);
    case 6: return new RigidBody(i);
    case 7: return new Collider(i);
    case 8: return new BoxCollider(i);
    case 9: return new AudioSource(i);
    case 10: return new Camera(i);
    case 11: return new Light(i);
    case 12: return new Actor(i);
    case 13: return new Widget(i);
    default: return new Component(i);
    }
}

NOINLINE long tick(Object **objs, int n, double dt) {
    long s = 0;
    for (int k = 0; k < n; k++) {
        objs[k]->update(dt);
        s += objs[k]->describe() + objs[k]->kind();
    }
    return s;
}

NOINLINE void destroy(Object *o) { delete o; }

int main(int argc, char **argv) {
    (void)argv;
    Object *objs[32];
    int n = 15 + (argc & 1);
    for (int k = 0; k < n; k++) objs[k] = make(k + argc, k * argc);
    Player *p = new Player(argc);
    Enemy *e = argc > 2 ? new Boss(argc) : new Enemy(argc);
    e->spot(p);
    p->aimAt(e);
    IInputListener *in = p;
    in->onKey(argc + 31);
    Panel *panel = new Panel(argc);
    Button *b = new Button(argc + 1);
    Label *l = new Label(argc + 2);
    panel->add(b);
    panel->add(l);
    panel->layout(argc, argc * 2);
    IClickable *c = b;
    long r = c->onClick(argc, argc * 2 + 1);
    RigidBody *rb = new RigidBody(argc);
    rb->bind(p);
    BoxCollider *bc = new BoxCollider(argc);
    Collider *cc = new Collider(argc + 1);
    r += bc->hits(cc) + cc->hits(bc);
    Spatial *cam = new Camera(argc);
    cam->moveTo(1, 2, (float)argc);
    objs[n++] = p;
    objs[n++] = e;
    objs[n++] = panel;
    objs[n++] = rb;
    objs[n++] = bc;
    objs[n++] = cc;
    objs[n++] = cam;
    for (int t = 0; t < argc + 2; t++) r += tick(objs, n, 0.016 * (t + 1));
    static_cast<Entity *>(e)->damage(argc * 7);
    std::printf("%ld\n", r);
    for (int k = 0; k < n; k++) destroy(objs[k]);
    return (int)(r & 0x7f);
}
