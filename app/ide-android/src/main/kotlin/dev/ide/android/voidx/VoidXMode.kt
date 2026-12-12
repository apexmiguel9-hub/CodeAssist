package dev.ide.android.voidx

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember

import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.LifecycleOwner
import dev.ide.ui.ext.ViewModeContext
import org.json.JSONObject
import java.io.File
import kotlin.math.roundToInt

/**
 * Compose shell for VoidX mode inside CodeAssist's editor.
 *
 * Hosts the real Vulkan [VoidXSurfaceView] connected to the persistent [VoidXService] Rust engine
 * session. The session lives in the process-scoped singleton: Compose recompositions and view-mode
 * transitions (Code -> VoidX -> Preview/Split -> VoidX) neither recreate it nor detach its surface.
 * Only [VoidXSurfaceView.surfaceCreated/surfaceChanged/surfaceDestroyed] attach/detach the
 * `ANativeWindow` per the SurfaceView lifecycle.
 *
 * Layout (adaptable):
 *   - phone / narrow: top bar full width, then collapsible layer panel above the canvas,
 *     collapsible inspector below the canvas.
 *   - tablet / wide: layer panel on the left, canvas center, inspector on the right.
 *
 * Panel collapse state survives recomposition via [remember]; nothing here touches the Rust
 * session, wgpu, Vulkan or pan/zoom.
 */
@Composable
fun VoidXMode(context: ViewModeContext) {
    val androidContext = LocalContext.current
    val ready = remember(androidContext) { VoidXService.ensureInitialized(androidContext) }
    val status = VoidXService.status
    val fileName = remember(context.filePath) {
        File(context.filePath).name.ifEmpty { context.filePath }
    }

    LaunchedEffect(ready, context.filePath) {
        if (ready) {
            VoidXService.activateFile(context.filePath, context.text)
        }
    }

    val lifecycleOwner = androidContext as? LifecycleOwner
    DisposableEffect(lifecycleOwner) {
        val observer = LifecycleEventObserver { _, event ->
            when (event) {
                Lifecycle.Event.ON_PAUSE -> VoidXService.setPaused(true)
                Lifecycle.Event.ON_RESUME -> VoidXService.setPaused(false)
                else -> Unit
            }
        }
        lifecycleOwner?.lifecycle?.addObserver(observer)
        onDispose {
            lifecycleOwner?.lifecycle?.removeObserver(observer)
            VoidXService.setPaused(false)
        }
    }

    BoxWithConstraints(modifier = Modifier.fillMaxSize().background(Color(0xFF141720))) {
        val isWide = this.maxWidth >= 700.dp

        if (isWide) {
            WideLayout(
                context = context,
                ready = ready,
                status = status,
                fileName = fileName,
            )
        } else {
            NarrowLayout(
                context = context,
                ready = ready,
                status = status,
                fileName = fileName,
            )
        }
    }
}

/** Tablet / wide: layer panel left, canvas center, inspector right. */
@Composable
private fun WideLayout(
    context: ViewModeContext,
    ready: Boolean,
    status: VoidXSessionStatus,
    fileName: String,
) {
    Row(modifier = Modifier.fillMaxSize()) {
        VoidXLayersPanel(
            context = context,
            modifier = Modifier.width(260.dp),
        )

        Box(
            modifier = Modifier
                .fillMaxSize()
                .clipToBounds(),
            contentAlignment = Alignment.Center,
        ) {
            CanvasZone(
                ready = ready,
                status = status,
                fileName = fileName,
                context = context,
            )
        }

        VoidXInspectorPanel(
            context = context,
            modifier = Modifier.width(300.dp),
        )
    }
}

/** Phone / narrow: top bar, collapsible layer panel, canvas, collapsible inspector. */
@Composable
private fun NarrowLayout(
    context: ViewModeContext,
    ready: Boolean,
    status: VoidXSessionStatus,
    fileName: String,
) {
    Column(modifier = Modifier.fillMaxSize()) {
        VoidXTopBar(fileName = fileName, status = status)

        Box(
            modifier = Modifier
                .fillMaxSize()
                .clipToBounds(),
            contentAlignment = Alignment.Center,
        ) {
            CanvasZone(
                ready = ready,
                status = status,
                fileName = fileName,
                context = context,
            )
        }

        // Paneles colapsables: cuando están colapsados, solo ocupan su encabezado compacto
        // (wrap content). El canvas conserva el resto del espacio vertical.
        Column(modifier = Modifier.fillMaxWidth()) {
            VoidXLayersPanel(context = context)
            VoidXInspectorPanel(context = context)
        }
    }
}

/** Canvas zone: Vulkan SurfaceView when ready, unavailable notice otherwise. */
@Composable
private fun CanvasZone(
    context: ViewModeContext,
    ready: Boolean,
    status: VoidXSessionStatus,
    fileName: String,
) {
    val androidContext = LocalContext.current

    if (!ready) {
        Box(
            modifier = Modifier.fillMaxSize(),
            contentAlignment = Alignment.Center,
        ) {
            VoidXUnavailableNotice(
                loadStatus = status.loadStatus,
                error = status.error,
            )
        }
    } else {
        Box(
            modifier = Modifier.fillMaxSize(),
            contentAlignment = Alignment.Center,
        ) {
            AndroidView(
                modifier = Modifier.fillMaxSize(),
                factory = { ctx -> VoidXSurfaceView(ctx, VoidXService) },
                onRelease = { view -> view.detach() },
            )

            Box(
                modifier = Modifier.fillMaxWidth(),
                contentAlignment = Alignment.BottomStart,
            ) {
                VoidXBottomHud(
                    status = status,
                    modifier = Modifier.padding(10.dp),
                )
            }
        }
    }
}

/** Collapsible layer panel placeholder. State survives recomposition via remember. */
@Composable
private fun VoidXLayersPanel(
    context: ViewModeContext,
    modifier: Modifier = Modifier,
) {
    val expanded = remember { mutableStateOf(true) }

    Column(modifier = modifier) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 4.dp)
                .background(Color(0xFF1B1F2B))
                .clickable(onClick = { expanded.value = !expanded.value }),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text = "Layers",
                color = Color(0xFFEAF0FA),
                fontSize = 12.sp,
                fontWeight = FontWeight.SemiBold,
            )
            Text(
                text = " · placeholder",
                color = Color(0xFF9FB0CE),
                fontSize = 10.sp,
            )
            Text(
                text = if (expanded.value) "▾" else "▸",
                color = Color(0xFF9FB0CE),
            )
        }

        AnimatedVisibility(
            visible = expanded.value,
            enter = expandVertically() + fadeIn(),
            exit = shrinkVertically() + fadeOut(),
        ) {
            Surface(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(12.dp)
                    .background(Color(0xFF141720)),
                shape = RoundedCornerShape(8.dp),
                color = Color(0xFF1E222D),
            ) {
                Column(
                    modifier = Modifier.padding(12.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text(
                        text = "No layers yet.",
                        style = MaterialTheme.typography.bodyMedium,
                        color = Color(0xFFDCE5F5),
                    )
                    Text(
                        text = "Visual layer tree comes in U1.2.",
                        style = MaterialTheme.typography.bodySmall,
                        color = Color(0xFF9FB0CE),
                    )
                }
            }
        }
    }
}

/** Collapsible inspector panel placeholder. State survives recomposition via remember. */
@Composable
private fun VoidXInspectorPanel(
    context: ViewModeContext,
    modifier: Modifier = Modifier,
) {
    val expanded = remember { mutableStateOf(false) }

    Column(modifier = modifier) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 4.dp)
                .background(Color(0xFF1B1F2B))
                .clickable(onClick = { expanded.value = !expanded.value }),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text = "Inspector",
                color = Color(0xFFEAF0FA),
                fontSize = 12.sp,
                fontWeight = FontWeight.SemiBold,
            )
            Text(
                text = " · placeholder",
                color = Color(0xFF9FB0CE),
                fontSize = 10.sp,
            )
            Text(
                text = if (expanded.value) "▾" else "▸",
                color = Color(0xFF9FB0CE),
            )
        }

        AnimatedVisibility(
            visible = expanded.value,
            enter = expandVertically() + fadeIn(),
            exit = shrinkVertically() + fadeOut(),
        ) {
            Surface(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(12.dp)
                    .background(Color(0xFF141720)),
                shape = RoundedCornerShape(8.dp),
                color = Color(0xFF1E222D),
            ) {
                Column(
                    modifier = Modifier.padding(12.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text(
                        text = "Nothing selected.",
                        style = MaterialTheme.typography.bodyMedium,
                        color = Color(0xFFDCE5F5),
                    )
                    Text(
                        text = "Selection inspector comes in U1.2.",
                        style = MaterialTheme.typography.bodySmall,
                        color = Color(0xFF9FB0CE),
                    )
                }
            }
        }
    }
}

/** Top bar with existing tool chips and file name. */
@Composable
private fun VoidXTopBar(
    fileName: String,
    status: VoidXSessionStatus,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .background(Color(0xFF1B1F2B))
            .horizontalScroll(rememberScrollState())
            .padding(horizontal = 10.dp, vertical = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Text(
            text = "VoidX · $fileName",
            color = Color(0xFFEAF0FA),
            fontSize = 12.sp,
            fontWeight = FontWeight.SemiBold,
            modifier = Modifier.padding(end = 6.dp),
        )
        ToolChip("Move", active = status.tool == "move") {
            VoidXService.execute("tool.move")
        }
        ToolChip("Hand", active = status.tool == "hand") {
            VoidXService.execute("tool.hand")
        }
        ToolChip("+Rect") {
            val offset = (status.nodeCount % 6) * 22.0
            val params = JSONObject()
                .put("type", "rectangle")
                .put("x", 40.0 + offset)
                .put("y", 40.0 + offset)
                .put("width", 110.0)
                .put("height", 74.0)
                .put(
                    "props",
                    JSONObject()
                        .put("fill", "#4F8EF7")
                        .put("cornerRadius", 12.0),
                )
                .toString()
            VoidXService.execute("node.create", params)
        }
        ToolChip("+Circle") {
            val offset = (status.nodeCount % 6) * 22.0
            val params = JSONObject()
                .put("type", "ellipse")
                .put("x", 80.0 + offset)
                .put("y", 80.0 + offset)
                .put("width", 88.0)
                .put("height", 88.0)
                .put(
                    "props",
                    JSONObject().put("fill", "#2E8B57"),
                )
                .toString()
            VoidXService.execute("node.create", params)
        }
        ToolChip("Undo (${status.undoDepth})") {
            VoidXService.execute("edit.undo")
        }
        ToolChip("Fit") {
            VoidXService.execute("voidx.zoomFit")
        }
    }
}

@Composable
private fun ToolChip(
    label: String,
    active: Boolean = false,
    onClick: () -> Unit,
) {
    val bg = if (active) Color(0xFF315BA6) else Color(0xFF282E3E)
    Box(
        modifier = Modifier
            .clip(RoundedCornerShape(6.dp))
            .background(bg)
            .clickable(onClick = onClick)
            .padding(horizontal = 10.dp, vertical = 5.dp),
    ) {
        Text(
            text = label,
            color = Color(0xFFF0F4FC),
            fontSize = 11.sp,
            fontWeight = if (active) FontWeight.SemiBold else FontWeight.Normal,
        )
    }
}

@Composable
private fun VoidXBottomHud(
    status: VoidXSessionStatus,
    modifier: Modifier = Modifier,
) {
    val zoomPct = (status.zoom * 100.0).roundToInt()
    val msText = String.format("%.1f", status.lastRenderMs)
    val gpu = status.adapterName ?: "Vulkan initializing"
    val fmt = status.surfaceFormat ?: "pending"
    val errSuffix = status.error?.let { " · err: $it" } ?: ""

    Surface(
        modifier = modifier,
        shape = RoundedCornerShape(8.dp),
        color = Color(0xCC12151E),
    ) {
        Column(modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp)) {
            Text(
                text = "doc=${status.documentName.ifEmpty { "-" }} (#${status.docUid}) · nodes=${status.nodeCount} · sel=${status.selectionCount} · $zoomPct%",
                color = Color(0xFFDCE5F5),
                fontSize = 11.sp,
            )
            Text(
                text = "$gpu ($fmt) · frames=${status.frameCount} · ${msText}ms (${status.lastWork.ifEmpty { "-" }})$errSuffix",
                color = Color(0xFF9FB0CE),
                fontSize = 10.sp,
            )
        }
    }
}

@Composable
private fun VoidXUnavailableNotice(
    loadStatus: VoidXJni.LoadStatus,
    error: String?,
    modifier: Modifier = Modifier,
) {
    val detail = when (loadStatus) {
        is VoidXJni.LoadStatus.UnsupportedAbi ->
            "This PoC ships libvoidx.so for ${VoidXJni.REQUIRED_ABI} only. Device ABIs: ${loadStatus.deviceAbis.joinToString()}."
        is VoidXJni.LoadStatus.MissingBinary ->
            "libvoidx.so was not found in ${loadStatus.nativeLibraryDir}."
        is VoidXJni.LoadStatus.LoadFailed ->
            "Failed to load libvoidx.so: ${loadStatus.message}"
        else -> error ?: "VoidX native library is not loaded."
    }
    Surface(
        modifier = modifier.padding(24.dp),
        shape = RoundedCornerShape(12.dp),
        color = Color(0xFF1E222D),
    ) {
        Column(
            modifier = Modifier.padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Text(
                text = "VoidX Native Engine Unavailable",
                style = MaterialTheme.typography.titleSmall,
                color = Color(0xFFF2F5FA),
            )
            Text(
                text = detail,
                style = MaterialTheme.typography.bodySmall,
                color = Color(0xFFA9B7D0),
            )
        }
    }
}


