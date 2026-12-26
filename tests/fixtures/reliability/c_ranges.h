#ifndef C_RANGES_H
#define C_RANGES_H

#include <stdint.h>

/* Anonymous typedef struct */
typedef struct {
    uint16_t dig_T1;
    int16_t  dig_T2;
} anon_struct_t;

/* Named typedef struct with nested union/struct and braces in comments */
typedef struct NamedTag {
    union {
        struct {
            int a; /* fake } inside comment */
            int b;
        } inner;
        uint8_t raw[8];
    } payload;
    int flags;
} named_struct_t;

/* Typedef enum */
typedef enum {
    ST_OK = 0,
    ST_ERR = 1
} status_enum_t;

/* Allman brace and alias on next line */
typedef union
{
    uint32_t u;
    float f;
}
allman_union_t;

/* Simple typedefs */
typedef uint32_t simple_u32_t;
typedef int (*fp_cb_t)(int a, void *ctx);

/* Prototypes without body */
int proto_one(int a);

/**
 * Neighbor doc comment that must NOT be included by proto_one.
 */
int proto_multi(
    int a,
    int b
);

/* Multi-line macro */
#define MULTI_MACRO(x) \
    ((x) + 1)

/* Real function with braces in string and comment */
static inline int helper_fn(int x) {
    const char *s = "} fake brace";
    /* another } brace */
    return x + 1;
}

#endif
