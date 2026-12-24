package com.tazmenworld.bunnyandsize;

import android.app.NativeActivity;
import android.content.ActivityNotFoundException;
import android.content.ContentResolver;
import android.content.Intent;
import android.content.UriPermission;
import android.database.Cursor;
import android.graphics.Color;
import android.graphics.Insets;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.CancellationSignal;
import android.os.Environment;
import android.os.OperationCanceledException;
import android.os.ParcelFileDescriptor;
import android.os.storage.StorageManager;
import android.os.storage.StorageVolume;
import android.provider.DocumentsContract;
import android.provider.DocumentsContract.Document;
import android.view.DisplayCutout;
import android.view.View;
import android.view.Window;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.io.File;
import java.io.IOException;
import java.util.Locale;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicLong;
import java.util.concurrent.atomic.AtomicReference;

public final class BunnyActivity extends NativeActivity {
    private static final String EXTERNAL_STORAGE_PROVIDER = "com.android.externalstorage.documents";
    private static final int PICK_TREE = 1;
    private static final int SAVE_REPORT = 2;
    private static final int PAGE_SIZE = 128;
    private static final String REPORT_MIME = "application/x-ndjson";
    private static final AtomicLong NEXT_REPORT = new AtomicLong(1);
    private static final String[] DOCUMENT_COLUMNS = {
        Document.COLUMN_DOCUMENT_ID, Document.COLUMN_DISPLAY_NAME,
        Document.COLUMN_MIME_TYPE, Document.COLUMN_SIZE, Document.COLUMN_LAST_MODIFIED,
    };

    private final AtomicBoolean picking = new AtomicBoolean();
    private final AtomicReference<String> pickerResult = new AtomicReference<>();
    private final AtomicReference<String> reportResult = new AtomicReference<>();
    private final AtomicReference<ReportDestination> reportDestination = new AtomicReference<>();
    private final AtomicLong nextCursor = new AtomicLong(1);
    private final ConcurrentHashMap<Long, ChildCursor> childCursors = new ConcurrentHashMap<>();
    private final ConcurrentHashMap<CancellationSignal, Boolean> operations =
        new ConcurrentHashMap<>();
    private volatile float[] safeInsets = new float[4];
    private volatile boolean darkBars;
    private volatile boolean destroyed;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        getWindow().setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE);
        configureSystemBars();
    }

    private void configureSystemBars() {
        Window window = getWindow();
        View decor = window.getDecorView();
        window.addFlags(WindowManager.LayoutParams.FLAG_DRAWS_SYSTEM_BAR_BACKGROUNDS);
        window.clearFlags(WindowManager.LayoutParams.FLAG_TRANSLUCENT_STATUS
            | WindowManager.LayoutParams.FLAG_TRANSLUCENT_NAVIGATION);
        window.setStatusBarColor(Color.TRANSPARENT);
        // Navigation buttons on API 23–25 only support light glyphs.
        window.setNavigationBarColor(Build.VERSION.SDK_INT < 26 ? Color.BLACK : Color.TRANSPARENT);
        if (Build.VERSION.SDK_INT >= 30) {
            ModernWindow.enableEdgeToEdge(window);
        } else {
            if (Build.VERSION.SDK_INT >= 28) {
                CutoutWindow.enableShortEdges(window);
            }
            decor.setSystemUiVisibility(decor.getSystemUiVisibility()
                | View.SYSTEM_UI_FLAG_LAYOUT_STABLE
                | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION);
        }
        decor.setOnApplyWindowInsetsListener((view, insets) -> {
            updateSafeInsets(view, insets);
            // NativeActivity keeps its normal inset handling and child dispatch.
            return view.onApplyWindowInsets(insets);
        });
        applySystemBarAppearance();
        decor.requestApplyInsets();
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        if (hasFocus) {
            View decor = getWindow().getDecorView();
            WindowInsets insets = decor.getRootWindowInsets();
            if (insets != null) {
                updateSafeInsets(decor, insets);
            }
            applySystemBarAppearance();
        }
    }

    private void updateSafeInsets(View view, WindowInsets insets) {
        int[] pixels;
        if (Build.VERSION.SDK_INT >= 30) {
            pixels = ModernWindow.safeInsets(insets);
        } else {
            // Older SDKs include the keyboard in the system-window bottom inset.
            // Stable insets reserve only the bars, leaving ADJUST_RESIZE in charge of the IME.
            pixels = new int[] {insets.getStableInsetLeft(), insets.getStableInsetTop(),
                insets.getStableInsetRight(), insets.getStableInsetBottom()};
            if (Build.VERSION.SDK_INT >= 28) {
                CutoutWindow.includeSafeInsets(insets, pixels);
            }
        }
        float density = view.getResources().getDisplayMetrics().density;
        if (density <= 0.0f) {
            density = 1.0f;
        }
        // Publish all four dimensions together for the native rendering thread.
        safeInsets = new float[] {pixels[0] / density, pixels[1] / density,
            pixels[2] / density, pixels[3] / density};
    }

    public float[] bunnySafeInsets() {
        return safeInsets;
    }

    public void setBunnyDarkBars(boolean dark) {
        if (darkBars != dark) {
            darkBars = dark;
            runOnUiThread(this::applySystemBarAppearance);
        }
    }

    private void applySystemBarAppearance() {
        if (destroyed) {
            return;
        }
        if (Build.VERSION.SDK_INT >= 30) {
            ModernWindow.setDarkBars(getWindow(), darkBars);
        } else {
            View decor = getWindow().getDecorView();
            int lightAppearance = View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR;
            if (Build.VERSION.SDK_INT >= 26) {
                lightAppearance |= View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR;
            }
            int current = decor.getSystemUiVisibility();
            decor.setSystemUiVisibility(darkBars ? current & ~lightAppearance : current | lightAppearance);
        }
    }

    private static final class CutoutWindow {
        static void enableShortEdges(Window window) {
            WindowManager.LayoutParams layout = window.getAttributes();
            layout.layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES;
            window.setAttributes(layout);
        }

        static void includeSafeInsets(WindowInsets insets, int[] pixels) {
            DisplayCutout cutout = insets.getDisplayCutout();
            if (cutout != null) {
                pixels[0] = Math.max(pixels[0], cutout.getSafeInsetLeft());
                pixels[1] = Math.max(pixels[1], cutout.getSafeInsetTop());
                pixels[2] = Math.max(pixels[2], cutout.getSafeInsetRight());
                pixels[3] = Math.max(pixels[3], cutout.getSafeInsetBottom());
            }
        }
    }

    private static final class ModernWindow {
        static void enableEdgeToEdge(Window window) {
            window.setDecorFitsSystemWindows(false);
            window.setNavigationBarContrastEnforced(false);
            WindowManager.LayoutParams layout = window.getAttributes();
            layout.layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS;
            window.setAttributes(layout);
        }

        static int[] safeInsets(WindowInsets insets) {
            Insets safe = insets.getInsets(WindowInsets.Type.systemBars()
                | WindowInsets.Type.displayCutout());
            return new int[] {safe.left, safe.top, safe.right, safe.bottom};
        }

        static void setDarkBars(Window window, boolean dark) {
            WindowInsetsController controller = window.getInsetsController();
            if (controller != null) {
                int lightAppearance = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS
                    | WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS;
                controller.setSystemBarsAppearance(dark ? 0 : lightAppearance, lightAppearance);
            }
        }
    }

    public String bunnyStorageVolumes() throws JSONException {
        if (Build.VERSION.SDK_INT >= 24) {
            return VolumeAccess.list(this).toString();
        }
        JSONArray mounted = new JSONArray();
        if (isMounted(Environment.getExternalStorageState())) {
            mounted.put(new JSONObject().put("id", "primary").put("title", "").put("primary", true));
        }
        return mounted.toString();
    }

    public String bunnyVolumeForTree(String selectedTree) {
        Uri tree = requireTreeUri(Uri.parse(selectedTree));
        if (!EXTERNAL_STORAGE_PROVIDER.equals(tree.getAuthority())) {
            return null;
        }
        String id = DocumentsContract.getTreeDocumentId(tree);
        int colon = id.indexOf(':');
        if (colon < 1) {
            return null;
        }
        String volume = id.substring(0, colon).toLowerCase(Locale.ROOT);
        // The system Documents shortcut is rooted in the primary volume.
        return "home".equals(volume) ? "primary" : volume;
    }

    public boolean bunnyHasTreePermission(String selectedTree) {
        Uri tree = requireTreeUri(Uri.parse(selectedTree));
        for (UriPermission permission : getContentResolver().getPersistedUriPermissions()) {
            if (permission.isReadPermission() && tree.equals(permission.getUri())) {
                return true;
            }
        }
        return false;
    }

    public void requestBunnyTree(String volumeId) {
        Intent picker = Build.VERSION.SDK_INT >= 29 && !volumeId.isEmpty()
            ? VolumeAccess.picker(this, volumeId) : new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE);
        picker.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION
            | Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION
            | Intent.FLAG_GRANT_PREFIX_URI_PERMISSION);
        requestPicker(picker, PICK_TREE, pickerResult);
    }

    private static boolean isMounted(String state) {
        return Environment.MEDIA_MOUNTED.equals(state) || Environment.MEDIA_MOUNTED_READ_ONLY.equals(state);
    }

    private static final class VolumeAccess {
        private static String key(StorageVolume volume) {
            if (volume.isPrimary()) {
                return "primary";
            }
            String id = volume.getUuid();
            return id == null ? null : id.toLowerCase(Locale.ROOT);
        }

        static JSONArray list(BunnyActivity activity) throws JSONException {
            JSONArray mounted = new JSONArray();
            StorageManager manager = activity.getSystemService(StorageManager.class);
            if (manager == null) {
                return mounted;
            }
            for (StorageVolume volume : manager.getStorageVolumes()) {
                String id = key(volume);
                if (id == null || !isMounted(volume.getState())) {
                    continue;
                }
                JSONObject entry = new JSONObject().put("id", id)
                    .put("title", volume.getDescription(activity)).put("primary", volume.isPrimary());
                if (Build.VERSION.SDK_INT >= 30) {
                    addCapacity(volume.getDirectory(), entry);
                }
                mounted.put(entry);
            }
            return mounted;
        }

        private static void addCapacity(File mount, JSONObject entry) throws JSONException {
            if (mount == null) {
                return;
            }
            try {
                long total = mount.getTotalSpace();
                long free = mount.getFreeSpace();
                if (total > 0 && free >= 0 && free <= total) {
                    entry.put("total_bytes", total).put("free_bytes", free);
                }
            } catch (SecurityException ignored) {
                // Capacity is optional. Directory scans still require SAF consent.
            }
        }

        static Intent picker(BunnyActivity activity, String volumeId) {
            StorageManager manager = activity.getSystemService(StorageManager.class);
            if (manager != null) {
                for (StorageVolume volume : manager.getStorageVolumes()) {
                    if (volumeId.equals(key(volume)) && isMounted(volume.getState())) {
                        return volume.createOpenDocumentTreeIntent();
                    }
                }
            }
            return new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE);
        }
    }

    public void requestBunnyReport(String suggestedName) {
        Intent picker = new Intent(Intent.ACTION_CREATE_DOCUMENT);
        picker.addCategory(Intent.CATEGORY_OPENABLE);
        picker.setType(REPORT_MIME);
        picker.putExtra(Intent.EXTRA_TITLE, suggestedName);
        picker.addFlags(Intent.FLAG_GRANT_WRITE_URI_PERMISSION);
        requestPicker(picker, SAVE_REPORT, reportResult);
    }

    private void requestPicker(Intent picker, int requestCode, AtomicReference<String> result) {
        if (result.get() != null || !picking.compareAndSet(false, true)) {
            throw new IllegalStateException("A storage picker is already active");
        }
        if (requestCode == SAVE_REPORT) {
            reportDestination.set(null);
        }
        runOnUiThread(() -> {
            if (isFinishing() || destroyed) {
                finishPicker(result, "{\"kind\":\"cancelled\"}");
                return;
            }
            try {
                try {
                    startActivityForResult(picker, requestCode);
                } catch (ActivityNotFoundException error) {
                    if (requestCode != SAVE_REPORT) {
                        throw error;
                    }
                    picker.setType("application/octet-stream");
                    startActivityForResult(picker, requestCode);
                }
            } catch (SecurityException error) {
                finishPicker(result, "{\"kind\":\"denied\"}");
            } catch (RuntimeException error) {
                finishPicker(result, "{\"kind\":\"unavailable\"}");
            }
        });
    }

    public String takeBunnyTreeResult() {
        return pickerResult.getAndSet(null);
    }

    public String takeBunnyReportResult() {
        return reportResult.getAndSet(null);
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent result) {
        super.onActivityResult(requestCode, resultCode, result);
        switch (requestCode) {
            case PICK_TREE:
                finishTreeSelection(resultCode, result);
                break;
            case SAVE_REPORT:
                finishReportSelection(resultCode, result);
                break;
            default:
                break;
        }
    }

    private void finishTreeSelection(int resultCode, Intent result) {
        if (resultCode != RESULT_OK || result == null || result.getData() == null) {
            finishPicker(pickerResult, "{\"kind\":\"cancelled\"}");
            return;
        }

        Uri tree = result.getData();
        try {
            requireTreeUri(tree);
            if ((result.getFlags() & Intent.FLAG_GRANT_READ_URI_PERMISSION) == 0) {
                throw new SecurityException("The provider supplied no read permission");
            }
            getContentResolver().takePersistableUriPermission(
                tree, Intent.FLAG_GRANT_READ_URI_PERMISSION);
        } catch (SecurityException error) {
            finishPicker(pickerResult, "{\"kind\":\"denied\"}");
            return;
        } catch (RuntimeException error) {
            finishPicker(pickerResult, "{\"kind\":\"unavailable\"}");
            return;
        }

        // A provider can fetch the root title remotely. Leave Android's UI thread free.
        new Thread(() -> describeChosenTree(tree), "bunny-tree-selection").start();
    }

    private void finishReportSelection(int resultCode, Intent result) {
        if (resultCode != RESULT_OK || result == null || result.getData() == null) {
            finishPicker(reportResult, "{\"kind\":\"cancelled\"}");
            return;
        }
        Uri destination = result.getData();
        try {
            if (!ContentResolver.SCHEME_CONTENT.equals(destination.getScheme())
                    || !DocumentsContract.isDocumentUri(this, destination)
                    || (result.getFlags() & Intent.FLAG_GRANT_WRITE_URI_PERMISSION) == 0) {
                throw new SecurityException("The picker did not supply a writable document");
            }
            long token = NEXT_REPORT.getAndIncrement();
            reportDestination.set(new ReportDestination(token, destination));
            finishPicker(reportResult, "{\"kind\":\"selected\",\"token\":" + token + "}");
        } catch (SecurityException error) {
            finishPicker(reportResult, "{\"kind\":\"denied\"}");
        } catch (RuntimeException error) {
            finishPicker(reportResult, "{\"kind\":\"unavailable\"}");
        }
    }

    private void describeChosenTree(Uri tree) {
        try {
            String rootId = DocumentsContract.getTreeDocumentId(tree);
            JSONObject root = queryDocument(tree, rootId);
            if (!root.getBoolean("is_directory")) {
                throw new IOException("The selected document is not a directory");
            }
            JSONObject choice = new JSONObject();
            choice.put("kind", "selected");
            choice.put("tree_uri", tree.toString());
            choice.put("document_id", rootId);
            choice.put("title", root.getString("title"));
            finishPicker(pickerResult, choice.toString());
        } catch (OperationCanceledException error) {
            finishPicker(pickerResult, "{\"kind\":\"cancelled\"}");
        } catch (SecurityException error) {
            finishPicker(pickerResult, "{\"kind\":\"denied\"}");
        } catch (IOException | JSONException | RuntimeException error) {
            finishPicker(pickerResult, "{\"kind\":\"unavailable\"}");
        }
    }

    private void finishPicker(AtomicReference<String> target, String result) {
        if (!destroyed) {
            target.set(result);
        }
        picking.set(false);
    }

    private static Uri requireTreeUri(Uri uri) {
        if (!ContentResolver.SCHEME_CONTENT.equals(uri.getScheme())
                || !DocumentsContract.isTreeUri(uri)) {
            throw new IllegalArgumentException("Expected a Storage Access Framework tree URI");
        }
        return uri;
    }

    private CancellationSignal startOperation() {
        CancellationSignal signal = new CancellationSignal();
        operations.put(signal, true);
        if (destroyed) {
            operations.remove(signal);
            throw new OperationCanceledException();
        }
        return signal;
    }

    public void cancelBunnyOperations() {
        for (CancellationSignal signal : operations.keySet()) {
            signal.cancel();
        }
    }

    public long openBunnyChildren(String treeUri, String documentId) throws IOException {
        Uri tree = requireTreeUri(Uri.parse(treeUri));
        Uri uri = DocumentsContract.buildChildDocumentsUriUsingTree(tree, documentId);
        CancellationSignal signal = startOperation();
        Cursor cursor = null;
        boolean transferred = false;
        try {
            cursor = getContentResolver().query(uri, DOCUMENT_COLUMNS, null, null, null, signal);
            if (cursor == null) {
                throw new IOException("The provider returned no cursor");
            }
            signal.throwIfCanceled();
            long handle = nextCursor.getAndIncrement();
            childCursors.put(handle, new ChildCursor(cursor, signal));
            transferred = true;
            return handle;
        } finally {
            if (!transferred) {
                operations.remove(signal);
                if (cursor != null) {
                    cursor.close();
                }
            }
        }
    }

    public String nextBunnyChildren(long handle) throws IOException {
        ChildCursor page = childCursors.get(handle);
        if (page == null) {
            throw new IOException("The child cursor is no longer open");
        }
        return page.next();
    }

    public void closeBunnyChildren(long handle) {
        ChildCursor page = childCursors.remove(handle);
        if (page != null) {
            operations.remove(page.signal);
            page.close();
        }
    }

    public String queryBunnyDocument(String treeUri, String documentId) throws IOException {
        return queryDocument(requireTreeUri(Uri.parse(treeUri)), documentId).toString();
    }

    private JSONObject queryDocument(Uri tree, String documentId) throws IOException {
        Uri uri = DocumentsContract.buildDocumentUriUsingTree(tree, documentId);
        CancellationSignal signal = startOperation();
        try (Cursor cursor = getContentResolver().query(
                uri, DOCUMENT_COLUMNS, null, null, null, signal)) {
            signal.throwIfCanceled();
            if (cursor == null || !cursor.moveToFirst()) {
                throw new IOException("The provider returned no document");
            }
            checkCursorComplete(cursor);
            JSONObject metadata = document(cursor);
            if (!documentId.equals(requiredColumn(cursor, Document.COLUMN_DOCUMENT_ID))) {
                throw new IOException("The provider returned a different document");
            }
            signal.throwIfCanceled();
            return metadata;
        } finally {
            operations.remove(signal);
        }
    }

    public int openBunnyContent(String treeUri, String documentId) throws IOException {
        Uri tree = requireTreeUri(Uri.parse(treeUri));
        return openFile(DocumentsContract.buildDocumentUriUsingTree(tree, documentId), "r");
    }

    public int openBunnyReport(long token) throws IOException {
        ReportDestination chosen = reportDestination.get();
        if (chosen == null || chosen.token != token || !reportDestination.compareAndSet(chosen, null)) {
            throw new SecurityException("The report destination has expired");
        }
        // ACTION_CREATE_DOCUMENT creates a fresh destination. The grant remains temporary.
        return openFile(chosen.uri, "w");
    }

    private int openFile(Uri uri, String mode) throws IOException {
        CancellationSignal signal = startOperation();
        try (ParcelFileDescriptor file = getContentResolver().openFileDescriptor(uri, mode, signal)) {
            if (file == null) {
                throw new IOException("The provider returned no file descriptor");
            }
            signal.throwIfCanceled();
            // The caller owns the resulting file descriptor.
            return file.detachFd();
        } finally {
            operations.remove(signal);
        }
    }

    private static void checkCursorComplete(Cursor cursor) throws IOException {
        Bundle extras = cursor.getExtras();
        if (extras != null && (extras.getBoolean(DocumentsContract.EXTRA_LOADING, false)
                || extras.containsKey(DocumentsContract.EXTRA_ERROR))) {
            throw new IOException("The provider marked the result incomplete");
        }
    }

    private static JSONObject document(Cursor cursor) throws IOException {
        try {
            JSONObject row = new JSONObject();
            row.put("id", requiredColumn(cursor, Document.COLUMN_DOCUMENT_ID));
            row.put("title", requiredColumn(cursor, Document.COLUMN_DISPLAY_NAME));
            row.put("is_directory", Document.MIME_TYPE_DIR.equals(
                requiredColumn(cursor, Document.COLUMN_MIME_TYPE)));
            row.put("bytes", integerOrNull(cursor, Document.COLUMN_SIZE, 0));
            row.put("modified_ms", integerOrNull(cursor, Document.COLUMN_LAST_MODIFIED, 1));
            return row;
        } catch (JSONException error) {
            throw new IOException("Could not encode document metadata", error);
        }
    }

    private static String requiredColumn(Cursor cursor, String name) throws IOException {
        int index = cursor.getColumnIndex(name);
        if (index < 0 || cursor.isNull(index)) {
            throw new IOException("The provider omitted a required document column");
        }
        String value = cursor.getString(index);
        if (value.isEmpty()) {
            throw new IOException("The provider supplied an empty required document column");
        }
        return value;
    }

    private static Object integerOrNull(Cursor cursor, String name, int min) {
        int index = cursor.getColumnIndex(name);
        if (index < 0 || cursor.isNull(index) || cursor.getType(index) != Cursor.FIELD_TYPE_INTEGER) {
            return JSONObject.NULL;
        }
        long value = cursor.getLong(index);
        return value >= min ? Long.valueOf(value) : JSONObject.NULL;
    }

    private static final class ChildCursor {
        private final Cursor cursor;
        private final CancellationSignal signal;
        private boolean finished;
        private IOException pendingIoError;
        private RuntimeException pendingProviderError;

        ChildCursor(Cursor cursor, CancellationSignal signal) {
            this.cursor = cursor;
            this.signal = signal;
        }

        synchronized String next() throws IOException {
            if (pendingIoError != null) {
                throw pendingIoError;
            }
            if (pendingProviderError != null) {
                throw pendingProviderError;
            }
            JSONArray page = new JSONArray();
            try {
                while (!finished && page.length() < PAGE_SIZE) {
                    signal.throwIfCanceled();
                    if (!cursor.moveToNext()) {
                        checkCursorComplete(cursor);
                        finished = true;
                        break;
                    }
                    page.put(document(cursor));
                }
            } catch (IOException error) {
                if (page.length() == 0) {
                    throw error;
                }
                pendingIoError = error;
            } catch (RuntimeException error) {
                if (page.length() == 0) {
                    throw error;
                }
                pendingProviderError = error;
            }
            return page.toString();
        }

        synchronized void close() {
            finished = true;
            cursor.close();
        }
    }

    private static final class ReportDestination {
        private final long token;
        private final Uri uri;

        ReportDestination(long token, Uri uri) {
            this.token = token;
            this.uri = uri;
        }
    }

    @Override
    protected void onDestroy() {
        destroyed = true;
        pickerResult.set(null);
        reportResult.set(null);
        reportDestination.set(null);
        cancelBunnyOperations();
        // The native scan drops its cursor on its own thread after cancellation.
        super.onDestroy();
    }
}
