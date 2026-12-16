// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-Blastfurnace-app-store-exception
//
// C ABI for the Blastfurnace client core.
#pragma once
#include <stdint.h>

typedef struct BlastfurnaceHandle BlastfurnaceHandle;

BlastfurnaceHandle *blastfurnace_open(const char *data_dir, const char *key_hex, char **error_out);
char *blastfurnace_call(const BlastfurnaceHandle *handle, const char *request);
int32_t blastfurnace_unlock_biometric(const BlastfurnaceHandle *handle);
char *blastfurnace_new_key(void);
void blastfurnace_string_free(char *s);
void blastfurnace_close(BlastfurnaceHandle *handle);
