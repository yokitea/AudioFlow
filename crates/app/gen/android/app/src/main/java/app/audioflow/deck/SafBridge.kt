package app.audioflow.deck

import android.content.Intent
import android.net.Uri
import android.provider.DocumentsContract
import android.util.Log
import androidx.activity.ComponentActivity
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.contract.ActivityResultContracts
import org.json.JSONArray
import org.json.JSONObject

/** SAF host for the Rust opener and shelf walker. All UI work runs on the activity thread. */
object SafBridge {
    private var activity: ComponentActivity? = null
    private var launcher: ActivityResultLauncher<Uri?>? = null

    private const val TAG = "AFSaf"

    fun register(act: ComponentActivity) {
        activity = act
        launcher =
            act.registerForActivityResult(ActivityResultContracts.OpenDocumentTree()) { uri ->
                Log.i(TAG, "tree picked: $uri")
                if (uri != null) {
                    // Only the read/write mode flags are accepted here; the
                    // PERSISTABLE flag belongs to the returned Intent, not this call.
                    val flags =
                        Intent.FLAG_GRANT_READ_URI_PERMISSION or
                            Intent.FLAG_GRANT_WRITE_URI_PERMISSION
                    try {
                        act.contentResolver.takePersistableUriPermission(uri, flags)
                        Log.i(TAG, "persisted permission for $uri")
                    } catch (e: Exception) {
                        // Some providers do not persist grants; the session still works.
                        Log.w(TAG, "persist permission failed: ${e.message}")
                    }
                }
                onTreePicked(uri?.toString())
            }
        Log.i(TAG, "registered: launcher=${launcher != null}")
        registerBridge(this)
    }

    /** Hands this singleton to Rust; it calls back through a stored global ref. */
    @JvmStatic external fun registerBridge(bridge: Any)

    /** Called over JNI from a Rust command; launching a picker must happen on the UI thread. */
    @JvmStatic
    fun pickTree() {
        Log.i(TAG, "pickTree called: activity=${activity != null} launcher=${launcher != null}")
        activity?.runOnUiThread {
            if (launcher == null) {
                Log.e(TAG, "picker launcher is null")
            } else {
                launcher?.launch(null)
            }
        }
    }

    /**
     * Opens a document and transfers ownership of the fd to Rust.
     * Returns [fd, startOffset, length] (length -1 = unknown), or null on failure.
     */
    @JvmStatic
    fun openFd(uriString: String): LongArray? {
        val act = activity ?: return null
        return try {
            // AssetFileDescriptor carries startOffset/length; a plain
            // ParcelFileDescriptor does not.
            val afd = act.contentResolver.openAssetFileDescriptor(Uri.parse(uriString), "r")
                ?: return null
            val start = afd.startOffset
            val length = afd.length
            val fd = afd.parcelFileDescriptor.detachFd()
            afd.close()
            longArrayOf(fd.toLong(), start, length)
        } catch (e: Exception) {
            Log.e(TAG, "openFd failed for $uriString: ${e.message}")
            null
        }
    }

    @JvmStatic
    fun hasPermission(uriString: String): Boolean {
        val resolver = activity?.contentResolver ?: return false
        return resolver.persistedUriPermissions.any {
            it.uri.toString() == uriString && it.isReadPermission
        }
    }

    /** Recursive listing of a tree as a JSON array of document objects. */
    @JvmStatic
    fun listTree(uriString: String): String {
        val act = activity ?: return "[]"
        val root = Uri.parse(uriString)
        val resolver = act.contentResolver
        val out = JSONArray()
        val rootId =
            try {
                DocumentsContract.getTreeDocumentId(root)
            } catch (e: IllegalArgumentException) {
                return "[]"
            }
        // Tree document ids look like "primary:Music/Artist/Album"; the last
        // segment is the name a listener recognises.
        val rootFolder = rootId.substringAfterLast('/').ifBlank { "Album" }
        val queue = ArrayDeque<Pair<String, String>>()
        queue.add(rootId to rootFolder)
        val columns =
            arrayOf(
                DocumentsContract.Document.COLUMN_DOCUMENT_ID,
                DocumentsContract.Document.COLUMN_DISPLAY_NAME,
                DocumentsContract.Document.COLUMN_MIME_TYPE,
                DocumentsContract.Document.COLUMN_SIZE,
            )
        while (queue.isNotEmpty()) {
            val (docId, folderName) = queue.removeFirst()
            val children = DocumentsContract.buildChildDocumentsUriUsingTree(root, docId)
            val cursor = resolver.query(children, columns, null, null, null) ?: continue
            cursor.use { c ->
                while (c.moveToNext()) {
                    val childId = c.getString(0) ?: continue
                    val name = c.getString(1) ?: childId.substringAfterLast('/')
                    val mime = c.getString(2) ?: ""
                    val size = if (c.isNull(3)) 0L else c.getLong(3)
                    val isDir = mime == DocumentsContract.Document.MIME_TYPE_DIR
                    val childUri = DocumentsContract.buildDocumentUriUsingTree(root, childId)
                    val parentUri = DocumentsContract.buildDocumentUriUsingTree(root, docId)
                    out.put(
                        JSONObject()
                            .put("uri", childUri.toString())
                            .put("name", name)
                            .put("parent", parentUri.toString())
                            .put("folder", folderName)
                            .put("size", size)
                            .put("mime", mime)
                            .put("dir", isDir)
                    )
                    if (isDir) queue.add(childId to name)
                }
            }
        }
        return out.toString()
    }

    /** Implemented by Rust; completes the one-shot that pick_album_folders awaits. */
    @JvmStatic
    external fun onTreePicked(uri: String?)
}
