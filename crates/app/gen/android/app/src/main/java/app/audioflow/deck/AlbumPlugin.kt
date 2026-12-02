package app.audioflow.deck

import android.app.Activity
import android.content.ContentResolver
import android.content.Intent
import android.net.Uri
import android.provider.DocumentsContract
import app.tauri.annotation.ActivityCallback
import app.tauri.annotation.Command
import app.tauri.annotation.TauriPlugin
import androidx.activity.result.ActivityResult
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSArray
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin

/**
 * Picking an album folder and keeping read access to it across restarts.
 *
 * The dialog plugin's picker is `ACTION_GET_CONTENT`, whose read grant lasts only as long as the
 * task that received it: a shelf saved that way is dead the moment Android kills the process. This
 * plugin uses `ACTION_OPEN_DOCUMENT_TREE` instead and calls `takePersistableUriPermission`, so the
 * grant is recorded by the system and survives force-stop and reboot.
 *
 * It also walks the picked tree here rather than in Rust: only the provider can list documents, and
 * doing it through `ContentResolver.query` avoids opening every file just to learn its name. Rust
 * still does the audio work — this returns addresses and display names, never samples.
 *
 * Why a Tauri plugin and not `MainActivity`: an activity result has to be delivered to something
 * the Activity owns. Tauri's plugin base already registers an `ActivityResultLauncher` and routes
 * the result back to an `@ActivityCallback` method, so this rides the existing machinery instead
 * of overriding `onActivityResult` in generated code.
 */
@TauriPlugin
class AlbumPlugin(private val activity: Activity) : Plugin(activity) {

  companion object {
    /** Deep enough for "Artist/Album/CD1", shallow enough that a shared drive cannot stall us. */
    private const val MAX_DEPTH = 8

    /** A picked folder with more audio than this is not an album; refuse the rest and say so. */
    private const val MAX_FILES = 5000

    /**
     * Extensions the engine can decode. Filtering here keeps the scan from opening cover art,
     * cue sheets and playlists through JNI just to have the decoder reject them.
     */
    private val AUDIO_EXTENSIONS = setOf(
      "wav", "flac", "aif", "aiff", "aifc", "m4a", "mp4", "aac",
      "mp3", "ogg", "oga", "opus", "dsf", "dff"
    )
  }

  @Command
  fun pickFolder(invoke: Invoke) {
    val intent = Intent(Intent.ACTION_OPEN_DOCUMENT_TREE).apply {
      addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
      addFlags(Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION)
      addFlags(Intent.FLAG_GRANT_PREFIX_URI_PERMISSION)
    }
    try {
      startActivityForResult(invoke, intent, "folderPicked")
    } catch (ex: Exception) {
      invoke.reject(ex.message ?: "could not open the folder picker")
    }
  }

  @ActivityCallback
  fun folderPicked(invoke: Invoke, result: ActivityResult) {
    if (result.resultCode != Activity.RESULT_OK) {
      invoke.reject("cancelled")
      return
    }
    val data = result.data
    val tree = data?.data
    if (data == null || tree == null) {
      invoke.reject("the picker returned no folder")
      return
    }

    // Take only the read flag, masked out of what the provider actually granted. Handing
    // `data.flags` over raw would also try to persist write and prefix bits the provider never
    // offered, and one refused bit makes the whole call throw.
    val read = data.flags and Intent.FLAG_GRANT_READ_URI_PERMISSION
    if (read == 0) {
      invoke.reject("the provider granted no read access to that folder")
      return
    }
    try {
      activity.contentResolver.takePersistableUriPermission(tree, read)
    } catch (ex: SecurityException) {
      invoke.reject("the provider will not keep access to that folder (" + ex.message + ")")
      return
    }
    if (!isGranted(activity.contentResolver, tree)) {
      invoke.reject("access to that folder was not persisted")
      return
    }

    try {
      invoke.resolve(walk(activity.contentResolver, tree))
    } catch (ex: SecurityException) {
      invoke.reject("access to that folder was revoked")
    } catch (ex: Exception) {
      invoke.reject(ex.message ?: "could not read that folder")
    }
  }

  @Command
  fun listTree(invoke: Invoke) {
    val raw = invoke.getArgs().getString("tree")
    if (raw.isNullOrEmpty()) {
      invoke.reject("missing tree")
      return
    }
    val tree = Uri.parse(raw)
    val resolver = activity.contentResolver
    // A grant can be revoked from Settings while the app is running, and a revoked grant makes
    // every query throw. Check first so the deck can drop the shelf entry instead of showing an
    // album that dies on the first click.
    if (!isGranted(resolver, tree)) {
      invoke.reject("access to this folder was revoked")
      return
    }
    try {
      invoke.resolve(walk(resolver, tree))
    } catch (ex: SecurityException) {
      invoke.reject("access to this folder was revoked")
    } catch (ex: Exception) {
      invoke.reject(ex.message ?: "could not read this folder")
    }
  }

  @Command
  fun hasGrant(invoke: Invoke) {
    val raw = invoke.getArgs().getString("tree")
    val granted = !raw.isNullOrEmpty() && isGranted(activity.contentResolver, Uri.parse(raw))
    val answer = JSObject()
    answer.put("granted", granted)
    invoke.resolve(answer)
  }

  private fun isGranted(resolver: ContentResolver, tree: Uri): Boolean = try {
    val wanted = tree.toString()
    resolver.persistedUriPermissions.any { it.isReadPermission && it.uri.toString() == wanted }
  } catch (ex: Exception) {
    false
  }

  /**
   * Walk a tree and group the audio it contains by containing folder.
   *
   * A `ContentResolver` is the only thing that can answer "what is in this directory", and
   * `buildChildDocumentsUriUsingTree` is the documented way to ask without holding a file
   * descriptor per document. Files are addressed with `buildDocumentUriUsingTree`, which is the
   * URI form the engine's opener can turn into a seekable descriptor later.
   *
   * The picked folder itself is an album too — its own files are grouped under the empty folder
   * name, and Rust labels that group with the tree's display name.
   */
  private fun walk(resolver: ContentResolver, tree: Uri): JSObject {
    // A tree URI is not a document URI: `getDocumentId` rejects it ("Invalid URI") and only
    // `getTreeDocumentId` answers. Every child below is addressed by the id the provider gave, so
    // the root is the only place this distinction matters.
    val rootId = DocumentsContract.getTreeDocumentId(tree)
    val rootDoc = DocumentsContract.buildDocumentUriUsingTree(tree, rootId)
    val rootLabel = displayName(resolver, rootDoc) ?: "Selected folder"
    val albums = LinkedHashMap<String, MutableList<JSObject>>()
    var truncated = false
    var budget = MAX_FILES

    val projection = arrayOf(
      DocumentsContract.Document.COLUMN_DOCUMENT_ID,
      DocumentsContract.Document.COLUMN_DISPLAY_NAME,
      DocumentsContract.Document.COLUMN_MIME_TYPE
    )

    fun visit(documentId: String, relative: String, depth: Int) {
      if (depth > MAX_DEPTH || budget <= 0) {
        truncated = true
        return
      }
      val children = DocumentsContract.buildChildDocumentsUriUsingTree(tree, documentId)
      val cursor = try {
        resolver.query(children, projection, null, null, null)
      } catch (ex: Exception) {
        null
      }
      if (cursor == null) {
        truncated = true
        return
      }
      cursor.use { c ->
        while (c.moveToNext() && budget > 0) {
          val id = c.getString(0) ?: continue
          val name = c.getString(1) ?: continue
          val mime = c.getString(2) ?: ""
          if (mime == DocumentsContract.Document.MIME_TYPE_DIR) {
            val child = if (relative.isEmpty()) name else relative + "/" + name
            visit(id, child, depth + 1)
            continue
          }
          if (!isAudio(name, mime)) continue
          budget -= 1
          val file = JSObject()
          file.put("uri", DocumentsContract.buildDocumentUriUsingTree(tree, id).toString())
          file.put("name", name)
          albums.getOrPut(relative) { mutableListOf() }.add(file)
        }
      }
    }

    visit(rootId, "", 0)

    val out = JSObject()
    out.put("tree", tree.toString())
    out.put("label", rootLabel)
    val list = JSArray()
    for ((folder, files) in albums) {
      if (files.isEmpty()) continue
      files.sortBy { it.getString("name") }
      val album = JSObject()
      album.put("folder", folder)
      // The last segment is what a person calls the album ("Discs/Disc 1" → "Disc 1"); the
      // relative path stays authoritative for matching a shelf entry back to this group.
      album.put("label", if (folder.isEmpty()) rootLabel else folder.substringAfterLast('/'))
      album.put("files", JSArray(files))
      list.put(album)
    }
    out.put("albums", list)
    out.put("truncated", truncated)
    return out
  }

  private fun isAudio(name: String, mime: String): Boolean {
    if (mime.startsWith("audio/")) return true
    val ext = name.substringAfterLast('.', "").lowercase()
    return ext.isNotEmpty() && AUDIO_EXTENSIONS.contains(ext)
  }

  private fun displayName(resolver: ContentResolver, doc: Uri): String? = try {
    resolver.query(
      doc,
      arrayOf(DocumentsContract.Document.COLUMN_DISPLAY_NAME),
      null, null, null
    )?.use { c -> if (c.moveToFirst()) c.getString(0) else null }
  } catch (ex: Exception) {
    null
  }
}
