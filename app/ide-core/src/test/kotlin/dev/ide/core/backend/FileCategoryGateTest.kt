package dev.ide.core.backend

import dev.ide.ui.backend.FileCategory
import dev.ide.ui.backend.servesVisualEditor
import kotlin.test.Test
import kotlin.test.assertFalse
import kotlin.test.assertTrue

/** The pure category gate behind VoidX's view mode: which categories get the visual editor. */
class FileCategoryGateTest {

    @Test
    fun theVisualEditorServesUncategorisedAndVisualCategoriesButNotMainOrNetwork() {
        assertTrue(FileCategory.None.servesVisualEditor(), "an uncategorised file keeps every mode, as before categories")
        assertTrue(FileCategory.Ui.servesVisualEditor(), "UI is the visual category")
        assertTrue(FileCategory.Engine.servesVisualEditor(), "Engine carries the visual nodes")
        assertFalse(FileCategory.Main.servesVisualEditor(), "the entry point stays in a scoped essential code mode")
        assertFalse(FileCategory.Network.servesVisualEditor(), "API/auth/DB code stays in the code editor")
    }
}