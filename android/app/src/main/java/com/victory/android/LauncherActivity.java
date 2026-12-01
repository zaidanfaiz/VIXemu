package com.victory.android;

import android.app.Activity;
import android.app.ActivityManager;
import android.app.NativeActivity;
import android.content.Intent;
import android.content.pm.FeatureInfo;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.graphics.Color;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Environment;
import android.os.StatFs;
import android.provider.OpenableColumns;
import android.system.Os;
import android.system.OsConstants;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.View;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;
import android.widget.Toast;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Comparator;
import java.util.List;
import java.util.Locale;

/**
 * VIXemu Console Launcher GUI.
 *
 * Reads real device hardware specs (SoC, RAM, 4 KiB vs 16 KiB kernel page size,
 * Vulkan version, storage), estimates whether Xbox Series X|S titles can run on
 * this device, lets the user pick a GPU driver (System Adreno or custom Turnip
 * .so/.zip) and select/import an Xbox .exe, then launches NativeActivity.
 */
public class LauncherActivity extends Activity {

    private static final int REQ_PICK_EXE = 1001;
    private static final int REQ_PICK_DRIVER = 1002;
    private static final String SYSTEM_DRIVER = "System Adreno Vulkan (Default)";

    private File victoryDir;
    private File titlesDir;
    private File driversDir;
    private File configFile;

    private String selectedExePath = "";
    private String selectedDriver = SYSTEM_DRIVER;

    private TextView specSummaryView;
    private TextView verdictBadgeView;
    private TextView verdictDetailView;
    private LinearLayout driverListContainer;
    private LinearLayout gameListContainer;
    private Button launchButton;

    // Cached hardware telemetry
    private long pageSizeBytes;
    private double totalRamGb;
    private double availRamGb;
    private double freeStorageGb;
    private int cpuCores;
    private String vulkanVersionStr;
    private int vulkanMajor;
    private int vulkanMinor;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);

        victoryDir = new File(getFilesDir(), "victory");
        titlesDir = new File(victoryDir, "titles");
        driversDir = new File(victoryDir, "drivers");
        configFile = new File(victoryDir, "launcher.cfg");
        //noinspection ResultOfMethodCallIgnored
        titlesDir.mkdirs();
        //noinspection ResultOfMethodCallIgnored
        driversDir.mkdirs();

        loadSavedConfig();
        probeHardwareSpecs();
        setContentView(buildUi());
        refreshAll();
    }

    private void probeHardwareSpecs() {
        pageSizeBytes = Os.sysconf(OsConstants._SC_PAGESIZE);
        cpuCores = Runtime.getRuntime().availableProcessors();

        ActivityManager am = (ActivityManager) getSystemService(ACTIVITY_SERVICE);
        ActivityManager.MemoryInfo mi = new ActivityManager.MemoryInfo();
        if (am != null) {
            am.getMemoryInfo(mi);
            totalRamGb = mi.totalMem / (1024.0 * 1024.0 * 1024.0);
            availRamGb = mi.availMem / (1024.0 * 1024.0 * 1024.0);
        }

        StatFs stat = new StatFs(getFilesDir().getAbsolutePath());
        freeStorageGb = (stat.getAvailableBlocksLong() * stat.getBlockSizeLong())
                / (1024.0 * 1024.0 * 1024.0);

        vulkanMajor = 1;
        vulkanMinor = 0;
        vulkanVersionStr = "Unknown";
        FeatureInfo[] features = getPackageManager().getSystemAvailableFeatures();
        if (features != null) {
            for (FeatureInfo f : features) {
                if (PackageManager.FEATURE_VULKAN_HARDWARE_VERSION.equals(f.name)) {
                    int v = f.version;
                    vulkanMajor = (v >> 22) & 0x3FF;
                    vulkanMinor = (v >> 12) & 0x3FF;
                    int patch = v & 0xFFF;
                    vulkanVersionStr = String.format(Locale.US, "%d.%d.%d", vulkanMajor, vulkanMinor, patch);
                    break;
                }
            }
        }
    }

    private View buildUi() {
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setBackgroundColor(Color.parseColor("#0B0F17"));
        root.setPadding(dp(20), dp(14), dp(20), dp(14));

        // Header bar
        LinearLayout header = new LinearLayout(this);
        header.setOrientation(LinearLayout.HORIZONTAL);
        header.setGravity(Gravity.CENTER_VERTICAL);
        header.setPadding(0, 0, 0, dp(10));

        LinearLayout titleCol = new LinearLayout(this);
        titleCol.setOrientation(LinearLayout.VERTICAL);
        LinearLayout.LayoutParams titleLp = new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f);
        titleCol.setLayoutParams(titleLp);

        TextView title = new TextView(this);
        title.setText("VIXEMU");
        title.setTextColor(Color.parseColor("#F8FAFC"));
        title.setTextSize(TypedValue.COMPLEX_UNIT_SP, 22);
        title.setTypeface(Typeface.DEFAULT_BOLD);
        titleCol.addView(title);

        TextView subtitle = new TextView(this);
        subtitle.setText("Xbox Series X|S Compatibility Layer  |  " + deviceName());
        subtitle.setTextColor(Color.parseColor("#94A3B8"));
        subtitle.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        titleCol.addView(subtitle);
        header.addView(titleCol);

        Button refreshBtn = makeButton("REFRESH", "#1E293B", "#E2E8F0");
        refreshBtn.setOnClickListener(v -> {
            probeHardwareSpecs();
            refreshAll();
        });
        header.addView(refreshBtn);

        View spacer = new View(this);
        spacer.setLayoutParams(new LinearLayout.LayoutParams(dp(10), 1));
        header.addView(spacer);

        launchButton = makeButton("PLAY / LAUNCH", "#2563EB", "#FFFFFF");
        launchButton.setOnClickListener(v -> launchNativeHost());
        header.addView(launchButton);
        root.addView(header);

        // Main two-column split (Left: Specs + Driver, Right: Game Library)
        LinearLayout columns = new LinearLayout(this);
        columns.setOrientation(LinearLayout.HORIZONTAL);
        columns.setLayoutParams(new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, 0, 1f));

        // Left column (scrollable)
        ScrollView leftScroll = new ScrollView(this);
        leftScroll.setLayoutParams(new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.MATCH_PARENT, 0.46f));
        LinearLayout leftCol = new LinearLayout(this);
        leftCol.setOrientation(LinearLayout.VERTICAL);
        leftCol.setPadding(0, 0, dp(10), 0);

        // Card 1: Hardware Specs & Compatibility Meter
        LinearLayout specCard = makeCard();
        specCard.addView(makeSectionTitle("SPEK HP & KESIAPAN GAME"));
        verdictBadgeView = new TextView(this);
        verdictBadgeView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13);
        verdictBadgeView.setTypeface(Typeface.DEFAULT_BOLD);
        verdictBadgeView.setPadding(dp(10), dp(6), dp(10), dp(6));
        LinearLayout.LayoutParams badgeLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        badgeLp.topMargin = dp(6);
        badgeLp.bottomMargin = dp(6);
        verdictBadgeView.setLayoutParams(badgeLp);
        specCard.addView(verdictBadgeView);

        verdictDetailView = new TextView(this);
        verdictDetailView.setTextColor(Color.parseColor("#CBD5E1"));
        verdictDetailView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11.5f);
        specCard.addView(verdictDetailView);

        specSummaryView = new TextView(this);
        specSummaryView.setTextColor(Color.parseColor("#94A3B8"));
        specSummaryView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11f);
        specSummaryView.setTypeface(Typeface.MONOSPACE);
        specSummaryView.setPadding(0, dp(8), 0, 0);
        specCard.addView(specSummaryView);
        leftCol.addView(specCard);

        // Card 2: GPU Driver Selector (System Adreno / Turnip)
        LinearLayout driverCard = makeCard();
        LinearLayout.LayoutParams dcLp = (LinearLayout.LayoutParams) driverCard.getLayoutParams();
        dcLp.topMargin = dp(10);
        driverCard.setLayoutParams(dcLp);

        LinearLayout driverHeader = new LinearLayout(this);
        driverHeader.setOrientation(LinearLayout.HORIZONTAL);
        driverHeader.setGravity(Gravity.CENTER_VERTICAL);
        TextView driverTitle = makeSectionTitle("DRIVER GPU VULKAN");
        driverTitle.setLayoutParams(new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));
        driverHeader.addView(driverTitle);

        Button importDriverBtn = makeButton("+ IMPORT TURNIP", "#1E293B", "#93C5FD");
        importDriverBtn.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11);
        importDriverBtn.setOnClickListener(v -> openFilePicker(REQ_PICK_DRIVER));
        driverHeader.addView(importDriverBtn);
        driverCard.addView(driverHeader);

        driverListContainer = new LinearLayout(this);
        driverListContainer.setOrientation(LinearLayout.VERTICAL);
        driverListContainer.setPadding(0, dp(8), 0, 0);
        driverCard.addView(driverListContainer);
        leftCol.addView(driverCard);

        leftScroll.addView(leftCol);
        columns.addView(leftScroll);

        // Right column: Game Library (.exe auto-scan)
        ScrollView rightScroll = new ScrollView(this);
        rightScroll.setLayoutParams(new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.MATCH_PARENT, 0.54f));
        LinearLayout rightCol = new LinearLayout(this);
        rightCol.setOrientation(LinearLayout.VERTICAL);
        rightCol.setPadding(dp(4), 0, 0, 0);

        LinearLayout gameCard = makeCard();
        LinearLayout gameHeader = new LinearLayout(this);
        gameHeader.setOrientation(LinearLayout.HORIZONTAL);
        gameHeader.setGravity(Gravity.CENTER_VERTICAL);
        TextView gameTitle = makeSectionTitle("LIBRARY GAME XBOX (.EXE)");
        gameTitle.setLayoutParams(new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));
        gameHeader.addView(gameTitle);

        Button addExeBtn = makeButton("+ TAMBAH .EXE", "#1D4ED8", "#FFFFFF");
        addExeBtn.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11);
        addExeBtn.setOnClickListener(v -> openFilePicker(REQ_PICK_EXE));
        gameHeader.addView(addExeBtn);
        gameCard.addView(gameHeader);

        TextView pathHint = new TextView(this);
        pathHint.setText("Auto-scan: " + titlesDir.getAbsolutePath());
        pathHint.setTextColor(Color.parseColor("#64748B"));
        pathHint.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10.5f);
        pathHint.setPadding(0, dp(4), 0, dp(8));
        gameCard.addView(pathHint);

        gameListContainer = new LinearLayout(this);
        gameListContainer.setOrientation(LinearLayout.VERTICAL);
        gameCard.addView(gameListContainer);

        rightCol.addView(gameCard);
        rightScroll.addView(rightCol);
        columns.addView(rightScroll);

        root.addView(columns);
        return root;
    }

    private void refreshAll() {
        renderHardwareAndVerdict();
        renderDriverList();
        renderGameList();
    }

    private void renderHardwareAndVerdict() {
        boolean page4k = (pageSizeBytes == 4096);
        boolean vulkan12 = (vulkanMajor > 1) || (vulkanMajor == 1 && vulkanMinor >= 2);

        String badgeText;
        String badgeBg;
        String badgeFg;
        StringBuilder detail = new StringBuilder();

        if (!page4k) {
            badgeText = "TIDAK KOMPATIBEL (KERNEL " + (pageSizeBytes / 1024) + " KiB)";
            badgeBg = "#450A0A";
            badgeFg = "#FCA5A5";
            detail.append("- FEXCore wajib kernel 4 KiB; HP ini memakai ").append(pageSizeBytes / 1024).append(" KiB.\n");
        } else if (totalRamGb < 7.5 || !vulkan12) {
            badgeText = "KURANG MEMADAI (SPEK DI BAWAH TARGET)";
            badgeBg = "#450A0A";
            badgeFg = "#FCA5A5";
            if (totalRamGb < 7.5) {
                detail.append("- RAM di bawah 8 GB berisiko OOM untuk game Xbox Series.\n");
            }
            if (!vulkan12) {
                detail.append("- Vulkan < 1.2 tidak mendukung timeline semaphore & bindless.\n");
            }
        } else if (totalRamGb >= 11.5) {
            badgeText = "SIAP / OPTIMAL (BISA MAKAN GAME TARGET)";
            badgeBg = "#052E16";
            badgeFg = "#86EFAC";
            detail.append("- Kernel 4 KiB (FEXCore OK), RAM >= 12 GB, Vulkan ").append(vulkanVersionStr).append(" OK.\n");
        } else {
            badgeText = "TERBATAS (PERLU TUNING MEMORI)";
            badgeBg = "#451A03";
            badgeFg = "#FCD34D";
            detail.append("- Kernel 4 KiB & Vulkan OK, tetapi RAM 8-11 GB butuh batas staging ketat.\n");
        }

        if (selectedExePath != null && !selectedExePath.isEmpty()) {
            File exe = new File(selectedExePath);
            if (exe.isFile() && isValidAmd64Pe(exe)) {
                detail.append("- Game terpilih: ").append(exe.getName()).append(" (PE32+ x86-64 valid).");
            } else {
                detail.append("- File terpilih bukan PE32+ x86-64 yang valid.");
            }
        } else {
            detail.append("- Belum ada .exe dipilih (mode uji Vulkan + HUD + Gamepad siap jalan).");
        }

        verdictBadgeView.setText(badgeText);
        verdictBadgeView.setTextColor(Color.parseColor(badgeFg));
        verdictBadgeView.setBackground(makeRoundedBg(badgeBg, badgeFg, 8));
        verdictDetailView.setText(detail.toString());

        String soc = Build.VERSION.SDK_INT >= 31 ? Build.SOC_MODEL : Build.HARDWARE;
        String specText = String.format(
                Locale.US,
                "Device  : %s\nSoC     : %s (%d cores)\nRAM     : %.1f GB total (%.1f GB free)\nPageSize: %d B (%s)\nVulkan  : %s\nStorage : %.1f GB free",
                deviceName(),
                soc,
                cpuCores,
                totalRamGb,
                availRamGb,
                pageSizeBytes,
                page4k ? "4 KiB OK" : "NON-4K",
                vulkanVersionStr,
                freeStorageGb
        );
        specSummaryView.setText(specText);
    }

    private void renderDriverList() {
        driverListContainer.removeAllViews();
        List<String> drivers = new ArrayList<>();
        drivers.add(SYSTEM_DRIVER);
        File[] files = driversDir.listFiles();
        if (files != null) {
            Arrays.sort(files, Comparator.comparing(File::getName));
            for (File f : files) {
                if (f.isFile()) {
                    drivers.add(f.getName());
                }
            }
        }
        for (String name : drivers) {
            boolean active = name.equals(selectedDriver);
            TextView item = new TextView(this);
            item.setText((active ? "[AKTIF] " : "        ") + name);
            item.setTextColor(Color.parseColor(active ? "#93C5FD" : "#CBD5E1"));
            item.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
            item.setPadding(dp(10), dp(8), dp(10), dp(8));
            item.setBackground(makeRoundedBg(active ? "#1E3A5F" : "#0F172A", active ? "#3B82F6" : "#1E293B", 8));
            LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
            lp.bottomMargin = dp(6);
            item.setLayoutParams(lp);
            item.setOnClickListener(v -> {
                selectedDriver = name;
                saveConfig();
                renderDriverList();
            });
            driverListContainer.addView(item);
        }
    }

    private void renderGameList() {
        gameListContainer.removeAllViews();
        List<File> found = scanExeFiles();
        if (found.isEmpty()) {
            TextView empty = new TextView(this);
            empty.setText("Belum ada file .exe terdeteksi.\nKlik '+ TAMBAH .EXE' atau salin file .exe ke:\n"
                    + titlesDir.getAbsolutePath());
            empty.setTextColor(Color.parseColor("#94A3B8"));
            empty.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
            empty.setPadding(dp(10), dp(14), dp(10), dp(14));
            empty.setBackground(makeRoundedBg("#0F172A", "#1E293B", 8));
            gameListContainer.addView(empty);
            return;
        }

        for (File exe : found) {
            boolean selected = exe.getAbsolutePath().equals(selectedExePath);
            boolean peOk = isValidAmd64Pe(exe);
            double mb = exe.length() / (1024.0 * 1024.0);

            LinearLayout row = new LinearLayout(this);
            row.setOrientation(LinearLayout.VERTICAL);
            row.setPadding(dp(12), dp(10), dp(12), dp(10));
            row.setBackground(makeRoundedBg(
                    selected ? "#1E3A5F" : "#0F172A",
                    selected ? "#3B82F6" : "#1E293B",
                    10));
            LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
            lp.bottomMargin = dp(8);
            row.setLayoutParams(lp);

            TextView nameView = new TextView(this);
            nameView.setText((selected ? "▶ " : "") + exe.getName());
            nameView.setTextColor(Color.parseColor("#F8FAFC"));
            nameView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14);
            nameView.setTypeface(Typeface.DEFAULT_BOLD);
            row.addView(nameView);

            TextView metaView = new TextView(this);
            metaView.setText(String.format(
                    Locale.US,
                    "%.1f MB  |  %s  |  %s",
                    mb,
                    peOk ? "PE32+ x86-64 VALID" : "HEADER TIDAK DIKENAL",
                    exe.getParent()
            ));
            metaView.setTextColor(Color.parseColor(peOk ? "#86EFAC" : "#FCA5A5"));
            metaView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11);
            row.addView(metaView);

            row.setOnClickListener(v -> {
                selectedExePath = exe.getAbsolutePath();
                saveConfig();
                refreshAll();
            });
            gameListContainer.addView(row);
        }
    }

    private List<File> scanExeFiles() {
        List<File> out = new ArrayList<>();
        collectExes(titlesDir, out);
        File extDir = new File(Environment.getExternalStorageDirectory(), "VIXemu/titles");
        if (extDir.isDirectory() && extDir.canRead()) {
            collectExes(extDir, out);
        }
        out.sort(Comparator.comparing(File::getName));
        if ((selectedExePath == null || selectedExePath.isEmpty()) && !out.isEmpty()) {
            selectedExePath = out.get(0).getAbsolutePath();
            saveConfig();
        }
        return out;
    }

    private void collectExes(File dir, List<File> out) {
        File[] list = dir.listFiles();
        if (list == null) return;
        for (File f : list) {
            if (f.isFile() && f.getName().toLowerCase(Locale.US).endsWith(".exe")) {
                out.add(f);
            }
        }
    }

    /** Reads only the first 4 KiB header to check MZ + PE + AMD64 (0x8664). */
    private boolean isValidAmd64Pe(File file) {
        byte[] hdr = new byte[4096];
        try (FileInputStream fis = new FileInputStream(file)) {
            int n = fis.read(hdr);
            if (n < 0x40 || hdr[0] != 'M' || hdr[1] != 'Z') {
                return false;
            }
            int peOff = (hdr[0x3C] & 0xFF)
                    | ((hdr[0x3D] & 0xFF) << 8)
                    | ((hdr[0x3E] & 0xFF) << 16)
                    | ((hdr[0x3F] & 0xFF) << 24);
            if (peOff < 0 || peOff + 6 > n) {
                return false;
            }
            if (hdr[peOff] != 'P' || hdr[peOff + 1] != 'E' || hdr[peOff + 2] != 0 || hdr[peOff + 3] != 0) {
                return false;
            }
            int machine = (hdr[peOff + 4] & 0xFF) | ((hdr[peOff + 5] & 0xFF) << 8);
            return machine == 0x8664;
        } catch (Exception ignored) {
            return false;
        }
    }

    private void openFilePicker(int reqCode) {
        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        intent.setType("*/*");
        startActivityForResult(intent, reqCode);
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (resultCode != RESULT_OK || data == null || data.getData() == null) {
            return;
        }
        Uri uri = data.getData();
        String name = queryDisplayName(uri);
        if (requestCode == REQ_PICK_EXE) {
            if (!name.toLowerCase(Locale.US).endsWith(".exe")) {
                Toast.makeText(this, "Pilih file .exe game Xbox", Toast.LENGTH_SHORT).show();
                return;
            }
            File dst = new File(titlesDir, name);
            if (copyUriToFile(uri, dst)) {
                selectedExePath = dst.getAbsolutePath();
                saveConfig();
                refreshAll();
                Toast.makeText(this, "Game ditambahkan: " + name, Toast.LENGTH_SHORT).show();
            }
        } else if (requestCode == REQ_PICK_DRIVER) {
            File dst = new File(driversDir, name);
            if (copyUriToFile(uri, dst)) {
                selectedDriver = name;
                saveConfig();
                refreshAll();
                Toast.makeText(this, "Driver diimpor: " + name, Toast.LENGTH_SHORT).show();
            }
        }
    }

    private String queryDisplayName(Uri uri) {
        String fallback = "imported_" + System.currentTimeMillis();
        try (Cursor c = getContentResolver().query(uri, null, null, null, null)) {
            if (c != null && c.moveToFirst()) {
                int idx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME);
                if (idx >= 0) {
                    String n = c.getString(idx);
                    if (n != null && !n.isEmpty()) return n;
                }
            }
        } catch (Exception ignored) {
        }
        return fallback;
    }

    private boolean copyUriToFile(Uri uri, File dst) {
        try (InputStream in = getContentResolver().openInputStream(uri);
             OutputStream out = new FileOutputStream(dst)) {
            if (in == null) return false;
            byte[] buf = new byte[65536];
            int n;
            while ((n = in.read(buf)) > 0) {
                out.write(buf, 0, n);
            }
            return true;
        } catch (Exception e) {
            Toast.makeText(this, "Gagal menyalin file: " + e.getMessage(), Toast.LENGTH_LONG).show();
            return false;
        }
    }

    private void loadSavedConfig() {
        if (!configFile.isFile()) return;
        try (FileInputStream fis = new FileInputStream(configFile)) {
            byte[] data = new byte[(int) Math.min(configFile.length(), 16384)];
            int n = fis.read(data);
            if (n <= 0) return;
            String text = new String(data, 0, n, StandardCharsets.UTF_8);
            for (String line : text.split("\n")) {
                int eq = line.indexOf('=');
                if (eq <= 0) continue;
                String k = line.substring(0, eq).trim();
                String v = line.substring(eq + 1).trim();
                if ("exe".equals(k)) selectedExePath = v;
                if ("driver".equals(k) && !v.isEmpty()) selectedDriver = v;
            }
        } catch (Exception ignored) {
        }
    }

    private void saveConfig() {
        String content = "exe=" + (selectedExePath == null ? "" : selectedExePath) + "\n"
                + "driver=" + (selectedDriver == null ? SYSTEM_DRIVER : selectedDriver) + "\n";
        try (FileOutputStream fos = new FileOutputStream(configFile)) {
            fos.write(content.getBytes(StandardCharsets.UTF_8));
        } catch (Exception ignored) {
        }
    }

    private void launchNativeHost() {
        saveConfig();
        Intent intent = new Intent(this, NativeActivity.class);
        startActivity(intent);
    }

    private String deviceName() {
        return Build.MANUFACTURER + " " + Build.MODEL;
    }

    private LinearLayout makeCard() {
        LinearLayout card = new LinearLayout(this);
        card.setOrientation(LinearLayout.VERTICAL);
        card.setPadding(dp(14), dp(12), dp(14), dp(12));
        card.setBackground(makeRoundedBg("#141B29", "#1E293B", 12));
        card.setLayoutParams(new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT));
        return card;
    }

    private TextView makeSectionTitle(String text) {
        TextView tv = new TextView(this);
        tv.setText(text);
        tv.setTextColor(Color.parseColor("#E2E8F0"));
        tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        tv.setTypeface(Typeface.DEFAULT_BOLD);
        return tv;
    }

    private Button makeButton(String text, String bgHex, String fgHex) {
        Button btn = new Button(this);
        btn.setText(text);
        btn.setTextColor(Color.parseColor(fgHex));
        btn.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        btn.setTypeface(Typeface.DEFAULT_BOLD);
        btn.setAllCaps(false);
        btn.setPadding(dp(14), dp(8), dp(14), dp(8));
        btn.setBackground(makeRoundedBg(bgHex, bgHex, 8));
        return btn;
    }

    private GradientDrawable makeRoundedBg(String fillHex, String strokeHex, int radiusDp) {
        GradientDrawable d = new GradientDrawable();
        d.setColor(Color.parseColor(fillHex));
        d.setStroke(dp(1), Color.parseColor(strokeHex));
        d.setCornerRadius(dp(radiusDp));
        return d;
    }

    private int dp(int value) {
        return Math.round(TypedValue.applyDimension(
                TypedValue.COMPLEX_UNIT_DIP, value, getResources().getDisplayMetrics()));
    }
}
