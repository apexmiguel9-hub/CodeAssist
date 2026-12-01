package dev.ide.android.voidx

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
                iconId = "sparkle",
                order = 100,
                appliesTo = { true },
                isDefault = { false },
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
