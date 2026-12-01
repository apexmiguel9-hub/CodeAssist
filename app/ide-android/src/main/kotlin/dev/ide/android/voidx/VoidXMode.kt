package dev.ide.android.voidx

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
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
 * Minimal Compose PoC surface for VoidX mode inside CodeAssist's editor.
 *
 * Hosts a real Vulkan [VoidXSurfaceView] connected to the persistent [VoidXService] Rust engine
 * session and tracks CodeAssist's active file + Activity lifecycle.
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

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(Color(0xFF141720)),
    ) {
        VoidXTopBar(
            fileName = fileName,
            status = status,
        )

        Box(
            modifier = Modifier
                .weight(1f)
                .fillMaxWidth()
                .clipToBounds(),
        ) {
            if (!ready) {
                VoidXUnavailableNotice(
                    loadStatus = status.loadStatus,
                    error = status.error,
                    modifier = Modifier.align(Alignment.Center),
                )
            } else {
                AndroidView(
                    modifier = Modifier.fillMaxSize(),
                    factory = { ctx -> VoidXSurfaceView(ctx, VoidXService) },
                    onRelease = { view -> view.detach() },
                )

                VoidXBottomHud(
                    status = status,
                    modifier = Modifier
                        .align(Alignment.BottomStart)
                        .padding(10.dp),
                )
            }
        }
    }
}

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
