package dev.ide.ui.backend

/**
 * A file's IDE category: the tooling and view modes the editor surfaces for it. This is CodeAssist-side
 * metadata (persisted in `.platform/file-categories.json`), never sent to the VoidXStudio engine — the
 * visual editor opens when a category enables it, without the engine knowing the category. [Main] is
 * auto-assigned to the app's entry point (MainActivity.kt) and is never offered in the new-file dialog.
 */
enum class FileCategory(val id: String, val label: String) {
    /** Uncategorised: the current default behaviour — every view mode stays available. */
    None("none", "None"),

    /** Visual interface: VoidX design plus the Compose preview (the base for future UI↔code sync). */
    Ui("ui", "UI"),

    /** Visual nodes plus the logic/state tooling. */
    Engine("engine", "Engine"),

    /** API, auth and database work: the code editor plus templates and help. */
    Network("network", "Network"),

    /** The app's entry point: a scoped essential mode. Auto-assigned, not user-pickable. */
    Main("main", "Main"),
    ;

    companion object {
        /** The category a stored id names, or null when the id is unknown (a newer category in an older build). */
        fun fromId(id: String): FileCategory? = entries.firstOrNull { it.id == id }
    }
}

/**
 * Whether a file of this category gets the visual editor (VoidX): the uncategorised default and the
 * visual interface category (Ui) do; Engine, the app's entry point (Main — a scoped essential mode)
 * and Network (API, auth and database code) stay in the code editor. Pure and here, beside the enum,
 * so the gate is unit-testable on any platform without a backend.
 */
fun FileCategory.servesVisualEditor(): Boolean = when (this) {
    FileCategory.None, FileCategory.Ui -> true
    FileCategory.Engine, FileCategory.Main, FileCategory.Network -> false
}