// Copyright (C) 2026 CodeAssist contributors
// SPDX-License-Identifier: GPL-3.0-or-later WITH Classpath-exception-2.0
package dev.ide.android.voidx

import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.activity.ComponentActivity
import androidx.test.ext.junit.runners.AndroidJUnit4
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import dev.ide.ui.StubBackend
import dev.ide.ui.ext.ViewModeContext

/**
 * Pruebas del shell Compose de VoidX (U1.1).
 *
 * Renderiza [VoidXMode] contra un [ViewModeContext] falso ([StubBackend]) y comprueba que el shell se
 * compone sin fallar y que la barra superior muestra el nombre del archivo. El canvas Vulkan real
 * ([VoidXSurfaceView]) y la sesión Rust ([VoidXService]) no se tocan: [VoidXService.ensureInitialized]
 * se ejecuta contra el dispositivo, pero las aserciones solo tocan elementos de Compose independientes
 * del estado nativo.
 *
 * Es una prueba instrumentada (androidTest) porque [VoidXMode] lee [androidx.compose.ui.platform.LocalContext]
 * y [VoidXService] usa JNI.
 */
@RunWith(AndroidJUnit4::class)
class VoidXModeShellTest {

    @get:Rule
    val activityRule = createAndroidComposeRule<ComponentActivity>()

    private val testBackend = StubBackend()
    private val viewModeContext = object : ViewModeContext {
        override val backend: dev.ide.ui.backend.IdeBackend = testBackend
        override val filePath = "/projects/sample/foo.kt"
        override val text = "fun main() {}"
        override fun replaceText(start: Int, end: Int, newText: String) {}
        override fun openFile(path: String, offset: Int) {}
    }

    @Before
    fun setUpContent() {
        activityRule.setContent {
            VoidXMode(viewModeContext)
        }
    }

    @Test
    fun topBarDisplaysFileName() {
        activityRule.onNodeWithText("VoidX · foo.kt").assertExists()
    }

    @Test
    fun layersPanelHeaderIsVisible() {
        activityRule.onNodeWithText("Layers").assertExists()
    }
}
