package dev.ide.core.backend

import dev.ide.ui.backend.FileCategory
import java.nio.file.Files
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

/** The category record (`.platform/file-categories.json`) and the rule that fills the gap without one. */
class FileCategoryStoreTest {

    @Test
    fun inferRuleMakesMainActivityMainAndEverythingElseNone() {
        assertEquals(FileCategory.Main, FileCategoryStore.inferRule("/p/app/src/main/java/com/example/MainActivity.kt"))
        assertEquals(FileCategory.None, FileCategoryStore.inferRule("/p/app/src/main/java/com/example/home.kt"))
        assertEquals(FileCategory.None, FileCategoryStore.inferRule("/p/MainActivity.txt"))
    }

    @Test
    fun categoryForInfersWithoutRecordingAnything() {
        val dir = Files.createTempDirectory("categories")
        val store = FileCategoryStore { dir }
        assertEquals(FileCategory.Main, store.categoryFor("$dir/MainActivity.kt"))
        assertEquals(FileCategory.None, store.categoryFor("$dir/home.kt"))
        assertFalse(dir.resolve(".platform/file-categories.json").toFile().exists(), "inference must not write the record")
    }

    @Test
    fun setCategoryPersistsAndReadsBack() {
        val dir = Files.createTempDirectory("categories")
        FileCategoryStore { dir }.setCategory("$dir/home.kt", FileCategory.Ui)
        // A fresh store over the same root reads the recorded choice back.
        assertEquals(FileCategory.Ui, FileCategoryStore { dir }.categoryFor("$dir/home.kt"))
        // Another file keeps its inferred category.
        assertEquals(FileCategory.None, FileCategoryStore { dir }.categoryFor("$dir/other.kt"))
        assertTrue(dir.resolve(".platform/file-categories.json").toFile().exists())
    }

    @Test
    fun clearCategoryFallsBackToInference() {
        val dir = Files.createTempDirectory("categories")
        val store = FileCategoryStore { dir }
        store.setCategory("$dir/home.kt", FileCategory.Network)
        assertEquals(FileCategory.Network, FileCategoryStore { dir }.categoryFor("$dir/home.kt"))
        store.clearCategory("$dir/home.kt")
        assertEquals(FileCategory.None, FileCategoryStore { dir }.categoryFor("$dir/home.kt"))
    }
}