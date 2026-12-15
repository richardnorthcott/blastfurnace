// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception
//
// C ABI for the Smithy client core.
#pragma once
#include <stdint.h>

typedef struct SmithyHandle SmithyHandle;

SmithyHandle *smithy_open(const char *data_dir, const char *key_hex, char **error_out);
char *smithy_call(const SmithyHandle *handle, const char *request);
int32_t smithy_unlock_biometric(const SmithyHandle *handle);
char *smithy_new_key(void);
void smithy_string_free(char *s);
void smithy_close(SmithyHandle *handle);
