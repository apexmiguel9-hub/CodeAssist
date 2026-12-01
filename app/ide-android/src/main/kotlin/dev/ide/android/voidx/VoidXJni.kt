package dev.ide.android.voidx

import android.content.Context
import android.os.Build
import android.os.Process
import android.view.Surface
import java.io.File

/**
 * Safe JNI bridge to `libvoidx.so`.
 *
 * Enforces the ABI loading contract: never calls `System.loadLibrary("voidx")` when the native
 * binary is absent for the device's active ABI.
 */
object VoidXJni {
    private const val LIB_NAME = "voidx"
    private const val LIB_FILE = "libvoidx.so"
    const val REQUIRED_ABI = "arm64-v8a"

    const val POINTER_DOWN = 0
    const val POINTER_MOVE = 1
    const val POINTER_UP = 2
    const val POINTER_CANCEL = 3
    const val POINTER_DOUBLE_TAP = 4
    const val POINTER_PAN_ZOOM = 5

    sealed interface LoadStatus {
        data object NotLoaded : LoadStatus
        data object Loaded : LoadStatus
        data class UnsupportedAbi(val deviceAbis: List<String>) : LoadStatus
        data class MissingBinary(val nativeLibraryDir: String) : LoadStatus
        data class LoadFailed(val message: String) : LoadStatus
    }

    @Volatile
    private var status: LoadStatus = LoadStatus.NotLoaded

    private val loadLock = Any()

    fun currentStatus(): LoadStatus = status

    fun isArm64Device(): Boolean =
        Process.is64Bit() && Build.SUPPORTED_64_BIT_ABIS.any { it == REQUIRED_ABI }

    fun ensureLoaded(context: Context): LoadStatus {
        val current = status
        if (current is LoadStatus.Loaded) return current

        synchronized(loadLock) {
            val recheck = status
            if (recheck is LoadStatus.Loaded) return recheck

            val supportedAbis = Build.SUPPORTED_ABIS.toList()
            if (!isArm64Device()) {
                return LoadStatus.UnsupportedAbi(supportedAbis).also { status = it }
            }

            val nativeDir = context.applicationInfo.nativeLibraryDir
            val libFile = File(nativeDir, LIB_FILE)
            if (!libFile.isFile) {
                return LoadStatus.MissingBinary(nativeDir).also { status = it }
            }

            return try {
                System.loadLibrary(LIB_NAME)
                LoadStatus.Loaded.also { status = it }
            } catch (t: Throwable) {
                LoadStatus.LoadFailed(t.message ?: t.javaClass.simpleName).also { status = it }
            }
        }
    }

    @JvmStatic
    external fun nativeInit(dataDir: String): Long

    @JvmStatic
    external fun nativeAttachSurface(
        handle: Long,
        surface: Surface,
        width: Int,
        height: Int,
        density: Float,
    ): Boolean

    @JvmStatic
    external fun nativeResize(
        handle: Long,
        width: Int,
        height: Int,
        density: Float,
    )

    @JvmStatic
    external fun nativeDetachSurface(handle: Long)

    @JvmStatic
    external fun nativeSetPaused(handle: Long, paused: Boolean)

    @JvmStatic
    external fun nativePointer(
        handle: Long,
        action: Int,
        x: Float,
        y: Float,
        dx: Float,
        dy: Float,
        scaleFactor: Float,
    )

    @JvmStatic
    external fun nativeExecute(
        handle: Long,
        command: String,
        paramsJson: String,
    ): String

    @JvmStatic
    external fun nativeDestroy(handle: Long)
}
