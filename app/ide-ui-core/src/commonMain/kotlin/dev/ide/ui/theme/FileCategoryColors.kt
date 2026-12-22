package dev.ide.ui.theme

import androidx.compose.ui.graphics.Color
import dev.ide.ui.backend.FileCategory

/**
 * The badge/chip colour per file category, tuned for the light and dark themes. Kept apart from
 * [IdeColors]: a category's colour is a fixed identity (UI is always purple, Engine always red), not a
 * theme role that shifts with the accent — so it lives beside the theme but is not a theme role.
 */
object FileCategoryColors {
    /** The colour of [category]'s badge or chip under the current theme. */
    fun of(category: FileCategory, isDark: Boolean): Color = when (category) {
        FileCategory.None -> if (isDark) GRAY_DARK else GRAY_LIGHT
        FileCategory.Ui -> if (isDark) PURPLE_DARK else PURPLE_LIGHT
        FileCategory.Engine -> if (isDark) RED_DARK else RED_LIGHT
        FileCategory.Network -> if (isDark) BLUE_DARK else BLUE_LIGHT
        FileCategory.Main -> if (isDark) GREEN_DARK else GREEN_LIGHT
    }

    private val GRAY_LIGHT = Color(0xFF8E8E93)
    private val GRAY_DARK = Color(0xFFAEAEB2)
    private val PURPLE_LIGHT = Color(0xFF7C4DFF)
    private val PURPLE_DARK = Color(0xFFB388FF)
    private val RED_LIGHT = Color(0xFFE53935)
    private val RED_DARK = Color(0xFFEF5350)
    private val BLUE_LIGHT = Color(0xFF1E88E5)
    private val BLUE_DARK = Color(0xFF42A5F5)
    private val GREEN_LIGHT = Color(0xFF43A047)
    private val GREEN_DARK = Color(0xFF66BB6A)
}