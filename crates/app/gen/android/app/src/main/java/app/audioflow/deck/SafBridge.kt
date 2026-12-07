package app.audioflow.deck

import android.content.Intent
import android.net.Uri
import android.provider.DocumentsContract
import androidx.activity.ComponentActivity
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.contract.ActivityResultContracts
import org.json.JSONArray
import org.json.JSONObject

/** SAF host for the Rust opener and shelf walker. All UI work runs on the activity thread. */
object SafBridge {
    private var activity: ComponentActivity? = null
    private var launcher: ActivityResultLauncher<Uri?>? = null

    fun register(act: ComponentActivity) {
        activity = act
        launcher =
            act.registerForActivityResult(ActivityResultContracts.OpenDocumentTree()) { uri ->
                if (uri != null) {
                    val flags =
                        Intent.FLAG_GRANT_READ_URI_PERMISSION or
                            Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION
                    try {
                        act.contentResolver.takePersistableUriPermission(uri, flags)
                    } catch (e: SecurityException) {
                        // Some providers do not persist grants; the session still works.
                    }
                }
                onTreePicked(uri?.toString())
            }
    }

    /** Called over JNI from a Rust command; launching a picker must happen on the UI thread. */
    @JvmStatic
    fun pickTree() {
        activity?.runOnUiThread { launcher?.launch(null) }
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
        val rootFolder = root.lastPathSegment ?: "Album"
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
