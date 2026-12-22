package dev.ide.ui.backend

import kotlin.jvm.Volatile

/**
 * The current project's per-file categories, for view-mode contributions registered before any
 * project is open — a mode's `appliesTo` runs with nothing but a path, long before a backend exists.
 *
 * The backend points [set] at its live category lookup when the file service is built. That lookup
 * reads the project root per call (and the store caches per root), so switching projects is never
 * stale; with no provider attached — or no project open — [of] answers [FileCategory.None], the
 * uncategorised default that keeps every mode available. JVM-only: the visual editor it gates is an
 * Android/desktop surface.
 */
object FileCategorySource {
    @Volatile private var provider: ((String) -> FileCategory)? = null

    /** Point the source at the live category lookup (the backend's file service), or null to detach. */
    fun set(provider: ((String) -> FileCategory)?) {
        FileCategorySource.provider = provider
    }

    /** The category of [path] in the current project, or [FileCategory.None] when none is attached. */
    fun of(path: String): FileCategory {
        val lookup = provider ?: return FileCategory.None
        return lookup(path)
    }
}