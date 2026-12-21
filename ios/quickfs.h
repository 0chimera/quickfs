// QuickFS for Swift. The other side of this is in core/src/lib.rs.

#pragma once

typedef struct QuickFS QuickFS;

/// Joins the network. Settings are kept in `folder` and received files in
/// `received`. Until someone changes it, this device goes by `name`. `changed`
/// is called from any thread when there is something new to show.
///
/// Returns NULL if that fails, and then `error` says why. Everything else keeps
/// running until the app ends.
QuickFS *_Nullable quickfs_open(const char *_Nonnull folder, const char *_Nonnull received,
                                const char *_Nonnull name, void (*_Nonnull changed)(void *_Nullable),
                                void *_Nullable context, char *_Nullable *_Nonnull error);

/// Runs a command, and returns what to show from then on. Both are JSON.
char *_Nonnull quickfs_run(const QuickFS *_Nonnull quickfs, const char *_Nonnull command);

/// Every text that came from here ends up here.
void quickfs_free(char *_Nullable text);
