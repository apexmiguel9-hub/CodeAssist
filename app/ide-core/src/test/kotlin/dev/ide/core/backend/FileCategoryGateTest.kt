package dev.ide.core.backend

import dev.ide.ui.backend.FileCategory
import dev.ide.ui.backend.FileCategorySource
import dev.ide.ui.backend.servesVisualEditor
import java.nio.file.Files
import kotlin.test.Test
import kotlin.test.assertFalse
import kotlin.test.assertTrue

/** The category gate behind VoidX's view mode: which categories get the visual editor. */
class FileCategoryGateTest {

    @Test
    fun theVisualEditorServesUncategorisedAndUiButNotEngineMainOrNetwork() {
        assertTrue(FileCategory.None.servesVisualEditor(), "an uncategorised file keeps every mode, as before categories")
        assertTrue(FileCategory.Ui.servesVisualEditor(), "UI is the visual category")
        assertFalse(FileCategory.Engine.servesVisualEditor(), "Engine stays in the code editor — only Ui and the uncategorised default get the visual editor")
        assertFalse(FileCategory.Main.servesVisualEditor(), "the entry point stays in a scoped essential code mode")
        assertFalse(FileCategory.Network.servesVisualEditor(), "API/auth/DB code stays in the code editor")
    }

    @Test
    fun theGateFollowsStoredCategoriesThroughTheSourceSeam() {
        // Temporary test files: a throwaway project root with one recorded category per file.
        val dir = Files.createTempDirectory("voidx-gate")
        val store = FileCategoryStore { dir }
        store.setCategory("$dir/screen.kt", FileCategory.Ui)
        store.setCategory("$dir/node.kt", FileCategory.Engine)
        store.setCategory("$dir/api.kt", FileCategory.Network)
        // The seam the view-mode contribution reads through: the backend's live lookup.
        FileCategorySource.set { path -> store.categoryFor(path) }
        try {
            assertTrue(FileCategorySource.of("$dir/screen.kt").servesVisualEditor(), "Ui enables the visual editor")
            assertFalse(FileCategorySource.of("$dir/node.kt").servesVisualEditor(), "Engine no longer enables it")
            assertFalse(FileCategorySource.of("$dir/api.kt").servesVisualEditor(), "Network stays in the code editor")
            assertFalse(FileCategorySource.of("$dir/MainActivity.kt").servesVisualEditor(), "the entry point infers Main and stays in the code editor")
            assertTrue(FileCategorySource.of("$dir/other.kt").servesVisualEditor(), "an uncategorised file keeps the visual editor (backward compatibility)")
        } finally {
            FileCategorySource.set(null)
        }
        dir.toFile().deleteRecursively()
    }
}