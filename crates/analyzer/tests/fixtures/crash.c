static inline __attribute__((always_inline)) int read_value(int *pointer) {
    return *pointer;
}

static inline __attribute__((always_inline)) int add_one(int *pointer) {
    return read_value(pointer) + 1;
}

int crash(int *pointer) {
    return add_one(pointer);
}
