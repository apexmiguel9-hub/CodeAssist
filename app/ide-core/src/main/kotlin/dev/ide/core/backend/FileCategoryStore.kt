package dev.ide.core.backend

import dev.ide.ui.backend.FileCategory
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.Paths
import kotlin.jvm.Volatile
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.contentOrNull

/**
 * Per-file IDE categories, persisted in `.platform/file-categories.json` beside the other workspace
 * state — the open-tabs pattern: best-effort, so a missing or unreadable file simply means "no
 * categories recorded". The object maps the project-relative path to the category id, so the record
 * survives a project move; a file with no recorded entry falls back to [inferRule], and inference
 * never writes, so opening an older project records nothing until the user explicitly categorises a
 * file.
 *
 * The parsed record is cached so the file tree (one category per node) and the view-mode gate never
 * re-read the file per call; [save] and a project-root change invalidate it. The cache is a `@Volatile`
 * reference to an immutable map, so concurrent readers never observe a torn state and a redundant
 * load is harmless.
 *
 * @param workspaceRoot the project root, read per call (a project can move or be none while a tree is
 *   still being built); null disables persistence, and every read then falls back to [inferRule].
 */
internal class FileCategoryStore(private val workspaceRoot: () -> Path?) {

    private val json = Json { ignoreUnknownKeys = true }

    @Volatile private var cache: Map<String, String>? = null
    @Volatile private var cachedRoot: Path? = null

    /** The recorded map for the current root: the cache when it is valid, else a fresh read. */
    private fun currentMap(): Map<String, String> {
        val root = workspaceRoot()
        val cached = cache
        if (cached != null && cachedRoot == root) return cached
        val loaded = loadFrom(root)
        cache = loaded
        cachedRoot = root
        return loaded
    }

    private fun loadFrom(root: Path?): Map<String, String> {
        val file = root?.resolve(FILE_NAME) ?: return emptyMap()
        return runCatching {
            val obj = json.decodeFromString(JsonObject.serializer(), file.toFile().readText())
            obj.entries.mapNotNull { (path, id) -> (id as? JsonPrimitive)?.contentOrNull?.let { path to it } }.toMap()
        }.getOrDefault(emptyMap())
    }

    private fun save(map: Map<String, String>) {
        val root = workspaceRoot() ?: return
        val file = root.resolve(FILE_NAME)
        runCatching {
            Files.createDirectories(file.parent)
            val obj = JsonObject(map.mapValues { (_, id) -> JsonPrimitive(id) })
            file.toFile().writeText(json.encodeToString(JsonObject.serializer(), obj))
            cache = map
            cachedRoot = root
        }
    }

    /**
     * The file's category: its recorded choice when there is one, otherwise [inferRule]. [path] is
     * absolute; the record is keyed by the project-relative path.
     */
    fun categoryFor(path: String): FileCategory {
        val relative = relativize(path) ?: return inferRule(path)
        val id = currentMap()[relative] ?: return inferRule(path)
        return FileCategory.fromId(id) ?: FileCategory.None
    }

    /** Record [path]'s category — an explicit choice — overwriting any previous one. */
    fun setCategory(path: String, category: FileCategory) {
        val relative = relativize(path) ?: return
        val map = currentMap().toMutableMap()
        map[relative] = category.id
        save(map)
    }

    /** Drop [path]'s recorded category, back to [inferRule]. */
    fun clearCategory(path: String) {
        val relative = relativize(path) ?: return
        val map = currentMap().toMutableMap()
        if (map.remove(relative) != null) save(map)
    }

    /** The project-relative, slash-separated form of [path], or null when it is not under the root. */
    private fun relativize(path: String): String? {
        val root = workspaceRoot() ?: return null
        return runCatching {
            val absolute = Paths.get(path)
            if (!absolute.startsWith(root)) return@runCatching null
            root.relativize(absolute).toString().replace('\\', '/')
        }.getOrNull()
    }

    companion object {
        private const val FILE_NAME = ".platform/file-categories.json"

        /**
         * The category a file takes with no recorded choice: the app's entry point is [FileCategory.Main],
         * everything else [FileCategory.None] — the current default behaviour, every mode available.
         */
        fun inferRule(path: String): FileCategory {
            val name = path.substringAfterLast('/').substringAfterLast('\\')
            return if (name == "MainActivity.kt") FileCategory.Main else FileCategory.None
        }
    }
}