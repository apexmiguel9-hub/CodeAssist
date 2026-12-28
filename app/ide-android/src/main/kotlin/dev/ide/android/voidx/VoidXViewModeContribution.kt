package dev.ide.android.voidx

import dev.ide.ui.backend.FileCategorySource
import dev.ide.ui.backend.servesVisualEditor
import dev.ide.ui.ext.EditorViewModeContribution
import dev.ide.ui.ext.UiContributionScope
import dev.ide.ui.ext.UiPlugin
import dev.ide.ui.ext.UiPluginHost

/**
 * Internal UI contribution registering VoidX as a native editor view mode beside Code, Preview,
 * and Split via [UiPluginHost] and [EditorViewModeContribution].
 */
object VoidXUiPlugin : UiPlugin {
    override val id: String = "dev.ide.voidx"

    override fun contributeUi(scope: UiContributionScope) {
        scope.viewMode(
            EditorViewModeContribution(
                id = "voidx",
                label = "VoidX",
                // The VX monogram (CaIcons.voidx), not the shared "sparkle" AI/chat glyph.
                iconId = "voidx",
                order = 100,
                // VoidX serves the visual interface category and the uncategorised default; Engine,
                // the entry point (Main) and Network (API/auth/DB code) stay in the code editor.
                // The category comes from FileCategorySource — the backend's live lookup, or None
                // before one is attached and for any file the project has not categorised — so the
                // gate follows the file.
                appliesTo = { path -> FileCategorySource.of(path).servesVisualEditor() },
                isDefault = { false },
                // Phase 4d Incremento A: the VoidX pane owns a SurfaceView with a real Vulkan
                // surface. Keeping it in the persistent host layer (never disposed on Code <->
                // Visual switches) is what eliminates the blue-screen bug: on-device, a
                // SurfaceView re-added after its surface was destroyed never receives a new one.
                // While covered by another mode, VoidXMode pauses the render thread through
                // ViewModeContext.hostCovered — the invisible host consumes no GPU/CPU work.
                persistentHost = true,
                content = { context -> VoidXMode(context) },
            ),
        )
    }
}

object VoidXViewModeContribution {
    fun register() {
        UiPluginHost.register(VoidXUiPlugin)
    }
}
