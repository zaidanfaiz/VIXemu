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
import android.provider.DocumentsContract;
import android.provider.OpenableColumns;
import android.provider.Settings;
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
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Locale;
import java.util.Set;

/**
 * VIXemu Modern Console Launcher GUI.
 *
 * Features a console-style left navigation rail (Library, Drivers, Device),
 * a gradient hero banner with live game readiness verdict, zero-copy game
 * folder library (.exe + assets/.rpf mounted as G:\), Turnip/Adreno GPU driver
 * manager, and real hardware spec telemetry with visual progress bars.
 */
public class LauncherActivity extends Activity {

    private static final int REQ_PICK_GAME_FOLDER = 1001;
    private static final int REQ_PICK_DRIVER = 1002;
    private static final String SYSTEM_DRIVER = "System Adreno Vulkan (Default)";

    private enum Tab { LIBRARY, DRIVERS, DEVICE }

    private static class GameEntry {
        String title;
        File folder;
        File exe;
        int assetCount;
        long exeBytes;
        boolean peValid;
    }

    private File victoryDir;
    private File titlesDir;
    private File driversDir;
    private File configFile;

    private Tab currentTab = Tab.LIBRARY;
    private final Set<String> registeredFolders = new LinkedHashSet<>();
    private String selectedGameDir = "";
    private String selectedExePath = "";
    private String selectedDriver = SYSTEM_DRIVER;

    // UI containers
    private LinearLayout navLibraryBtn;
    private LinearLayout navDriversBtn;
    private LinearLayout navDeviceBtn;
    private LinearLayout mainContentArea;

    // Hardware telemetry
    private long pageSizeBytes;
    private double totalRamGb;
    private double availRamGb;
    private double totalStorageGb;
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
        setContentView(buildRootShell());
        renderCurrentTab();
    }

    @Override
    protected void onResume() {
        super.onResume();
        probeHardwareSpecs();
        renderCurrentTab();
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

        StatFs stat = new StatFs(Environment.getExternalStorageDirectory().getAbsolutePath());
        totalStorageGb = (stat.getBlockCountLong() * stat.getBlockSizeLong())
                / (1024.0 * 1024.0 * 1024.0);
        freeStorageGb = (stat.getAvailableBlocksLong() * stat.getBlockSizeLong())
                / (1024.0 * 1024.0 * 1024.0);

        vulkanMajor = 1;
        vulkanMinor = 0;
        vulkanVersionStr = "1.0";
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

    private View buildRootShell() {
        LinearLayout shell = new LinearLayout(this);
        shell.setOrientation(LinearLayout.HORIZONTAL);
        shell.setBackgroundColor(Color.parseColor("#080B12"));

        // Left Console Navigation Rail
        LinearLayout sidebar = new LinearLayout(this);
        sidebar.setOrientation(LinearLayout.VERTICAL);
        sidebar.setBackgroundColor(Color.parseColor("#0E1420"));
        sidebar.setPadding(dp(14), dp(18), dp(14), dp(16));
        sidebar.setLayoutParams(new LinearLayout.LayoutParams(dp(188), LinearLayout.LayoutParams.MATCH_PARENT));

        TextView brand = new TextView(this);
        brand.setText("VIXEMU");
        brand.setTextColor(Color.parseColor("#F8FAFC"));
        brand.setTextSize(TypedValue.COMPLEX_UNIT_SP, 21);
        brand.setTypeface(Typeface.DEFAULT_BOLD);
        sidebar.addView(brand);

        TextView tag = new TextView(this);
        tag.setText("XBOX SERIES  |  ARM64");
        tag.setTextColor(Color.parseColor("#60A5FA"));
        tag.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10);
        tag.setTypeface(Typeface.DEFAULT_BOLD);
        tag.setPadding(0, dp(2), 0, dp(18));
        sidebar.addView(tag);

        navLibraryBtn = makeNavItem("LIBRARY", "Folder & Game", Tab.LIBRARY);
        navDriversBtn = makeNavItem("DRIVERS", "Adreno / Turnip", Tab.DRIVERS);
        navDeviceBtn = makeNavItem("SPEK HP", "Kesiapan & RAM", Tab.DEVICE);
        sidebar.addView(navLibraryBtn);
        sidebar.addView(navDriversBtn);
        sidebar.addView(navDeviceBtn);

        View flexSpacer = new View(this);
        flexSpacer.setLayoutParams(new LinearLayout.LayoutParams(1, 0, 1f));
        sidebar.addView(flexSpacer);

        // Quick readiness pill at bottom of sidebar
        TextView miniSpec = new TextView(this);
        boolean ok4k = (pageSizeBytes == 4096);
        miniSpec.setText(String.format(
                Locale.US,
                "%s\n%.0f GB RAM  |  %s\nVulkan %s",
                Build.MODEL,
                totalRamGb,
                ok4k ? "4K OK" : "16K ERR",
                vulkanVersionStr
        ));
        miniSpec.setTextColor(Color.parseColor("#94A3B8"));
        miniSpec.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10.5f);
        miniSpec.setPadding(dp(10), dp(10), dp(10), dp(10));
        miniSpec.setBackground(makeRoundedBg("#131C2E", "#1E293B", 10));
        sidebar.addView(miniSpec);

        shell.addView(sidebar);

        // Main scrollable content area
        ScrollView scroll = new ScrollView(this);
        scroll.setLayoutParams(new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.MATCH_PARENT, 1f));
        scroll.setFillViewport(true);

        mainContentArea = new LinearLayout(this);
        mainContentArea.setOrientation(LinearLayout.VERTICAL);
        mainContentArea.setPadding(dp(22), dp(18), dp(22), dp(20));
        scroll.addView(mainContentArea);
        shell.addView(scroll);

        return shell;
    }

    private LinearLayout makeNavItem(String title, String sub, Tab tab) {
        LinearLayout item = new LinearLayout(this);
        item.setOrientation(LinearLayout.VERTICAL);
        item.setPadding(dp(12), dp(10), dp(12), dp(10));
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        lp.bottomMargin = dp(8);
        item.setLayoutParams(lp);

        TextView t = new TextView(this);
        t.setText(title);
        t.setTextColor(Color.parseColor("#F1F5F9"));
        t.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f);
        t.setTypeface(Typeface.DEFAULT_BOLD);
        item.addView(t);

        TextView s = new TextView(this);
        s.setText(sub);
        s.setTextColor(Color.parseColor("#94A3B8"));
        s.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10.5f);
        item.addView(s);

        item.setOnClickListener(v -> {
            currentTab = tab;
            renderCurrentTab();
        });
        return item;
    }

    private void updateSidebarHighlight() {
        styleNav(navLibraryBtn, currentTab == Tab.LIBRARY);
        styleNav(navDriversBtn, currentTab == Tab.DRIVERS);
        styleNav(navDeviceBtn, currentTab == Tab.DEVICE);
    }

    private void styleNav(LinearLayout item, boolean active) {
        item.setBackground(makeRoundedBg(
                active ? "#1D3557" : "#0E1420",
                active ? "#3B82F6" : "#1E293B",
                10));
    }

    private void renderCurrentTab() {
        updateSidebarHighlight();
        mainContentArea.removeAllViews();
        switch (currentTab) {
            case LIBRARY:
                renderLibraryTab();
                break;
            case DRIVERS:
                renderDriversTab();
                break;
            case DEVICE:
                renderDeviceTab();
                break;
        }
    }

    private void renderLibraryTab() {
        List<GameEntry> games = scanGameFolders();
        GameEntry activeGame = findSelectedGame(games);

        // 1. Modern Gradient Hero Banner
        LinearLayout hero = new LinearLayout(this);
        hero.setOrientation(LinearLayout.HORIZONTAL);
        hero.setGravity(Gravity.CENTER_VERTICAL);
        hero.setPadding(dp(20), dp(18), dp(20), dp(18));
        GradientDrawable heroBg = new GradientDrawable(
                GradientDrawable.Orientation.TL_BR,
                new int[]{Color.parseColor("#162544"), Color.parseColor("#1E1B4B"), Color.parseColor("#0F172A")});
        heroBg.setCornerRadius(dp(16));
        heroBg.setStroke(dp(1), Color.parseColor("#334155"));
        hero.setBackground(heroBg);

        LinearLayout heroLeft = new LinearLayout(this);
        heroLeft.setOrientation(LinearLayout.VERTICAL);
        heroLeft.setLayoutParams(new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));

        TextView pill = new TextView(this);
        String verdictShort = computeShortVerdict();
        pill.setText(verdictShort);
        boolean ok = pageSizeBytes == 4096 && totalRamGb >= 11.5;
        pill.setTextColor(Color.parseColor(ok ? "#86EFAC" : "#FCD34D"));
        pill.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10.5f);
        pill.setTypeface(Typeface.DEFAULT_BOLD);
        pill.setPadding(dp(10), dp(4), dp(10), dp(4));
        pill.setBackground(makeRoundedBg(ok ? "#052E16" : "#451A03", ok ? "#22C55E" : "#F59E0B", 99));
        LinearLayout.LayoutParams pillLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        pillLp.bottomMargin = dp(8);
        pill.setLayoutParams(pillLp);
        heroLeft.addView(pill);

        TextView heroTitle = new TextView(this);
        heroTitle.setText(activeGame != null ? activeGame.title : "Siap Jalankan Game Xbox Series");
        heroTitle.setTextColor(Color.parseColor("#FFFFFF"));
        heroTitle.setTextSize(TypedValue.COMPLEX_UNIT_SP, 20);
        heroTitle.setTypeface(Typeface.DEFAULT_BOLD);
        heroLeft.addView(heroTitle);

        TextView heroSub = new TextView(this);
        if (activeGame != null) {
            heroSub.setText(String.format(
                    Locale.US,
                    "Mount G:\\ -> %s  |  %s (%.1f MB)  |  %d file aset\nDriver: %s",
                    activeGame.folder.getName(),
                    activeGame.exe.getName(),
                    activeGame.exeBytes / (1024.0 * 1024.0),
                    activeGame.assetCount,
                    selectedDriver
            ));
        } else {
            heroSub.setText("Tambahkan folder game (.exe + aset .rpf) untuk zero-copy mount G:\\,\natau tekan PLAY untuk membuka mode Vulkan + Virtual Gamepad HUD.");
        }
        heroSub.setTextColor(Color.parseColor("#CBD5E1"));
        heroSub.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11.5f);
        heroSub.setPadding(0, dp(4), dp(12), 0);
        heroLeft.addView(heroSub);
        hero.addView(heroLeft);

        Button playBtn = makeButton("▶  PLAY", "#2563EB", "#FFFFFF");
        playBtn.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14);
        playBtn.setPadding(dp(24), dp(14), dp(24), dp(14));
        playBtn.setOnClickListener(v -> launchNativeHost());
        hero.addView(playBtn);
        mainContentArea.addView(hero);

        // 2. Action Toolbar (Add Folder + Storage Permission)
        LinearLayout toolbar = new LinearLayout(this);
        toolbar.setOrientation(LinearLayout.HORIZONTAL);
        toolbar.setGravity(Gravity.CENTER_VERTICAL);
        toolbar.setPadding(0, dp(14), 0, dp(10));

        TextView libLabel = new TextView(this);
        libLabel.setText("LIBRARY FOLDER GAME (" + games.size() + ")");
        libLabel.setTextColor(Color.parseColor("#E2E8F0"));
        libLabel.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f);
        libLabel.setTypeface(Typeface.DEFAULT_BOLD);
        libLabel.setLayoutParams(new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));
        toolbar.addView(libLabel);

        if (Build.VERSION.SDK_INT >= 30 && !Environment.isExternalStorageManager()) {
            Button permBtn = makeButton("IZIN STORAGE PENUH", "#78350F", "#FDE68A");
            permBtn.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11);
            permBtn.setOnClickListener(v -> requestAllFilesAccess());
            toolbar.addView(permBtn);
            View gap = new View(this);
            gap.setLayoutParams(new LinearLayout.LayoutParams(dp(8), 1));
            toolbar.addView(gap);
        }

        Button addFolderBtn = makeButton("+ TAMBAH FOLDER GAME", "#1D4ED8", "#FFFFFF");
        addFolderBtn.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11.5f);
        addFolderBtn.setOnClickListener(v -> openFolderPicker());
        toolbar.addView(addFolderBtn);
        mainContentArea.addView(toolbar);

        // 3. Game Cards Grid (2 columns per row)
        if (games.isEmpty()) {
            LinearLayout empty = makeCard();
            TextView msg = new TextView(this);
            msg.setText("Belum ada folder game Xbox terdeteksi.\n\n"
                    + "1. Taruh folder game kamu (berisi .exe + folder aset .rpf) di:\n"
                    + "   /sdcard/VIXemu/Games/<NamaGame>/\n"
                    + "2. Atau klik '+ TAMBAH FOLDER GAME' di atas untuk memilih folder langsung\n"
                    + "   (zero-copy: aset ratusan GB tidak disalin, langsung dibaca on-demand via pread).");
            msg.setTextColor(Color.parseColor("#94A3B8"));
            msg.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
            empty.addView(msg);
            mainContentArea.addView(empty);
            return;
        }

        LinearLayout currentRow = null;
        for (int i = 0; i < games.size(); i++) {
            if (i % 2 == 0) {
                currentRow = new LinearLayout(this);
                currentRow.setOrientation(LinearLayout.HORIZONTAL);
                LinearLayout.LayoutParams rowLp = new LinearLayout.LayoutParams(
                        LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
                rowLp.bottomMargin = dp(10);
                currentRow.setLayoutParams(rowLp);
                mainContentArea.addView(currentRow);
            }
            GameEntry g = games.get(i);
            boolean selected = g.exe.getAbsolutePath().equals(selectedExePath);
            LinearLayout card = buildGameCard(g, selected);
            LinearLayout.LayoutParams cLp = new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f);
            if (i % 2 == 0) cLp.rightMargin = dp(6);
            else cLp.leftMargin = dp(6);
            card.setLayoutParams(cLp);
            currentRow.addView(card);
        }
        if (games.size() % 2 == 1 && currentRow != null) {
            View filler = new View(this);
            filler.setLayoutParams(new LinearLayout.LayoutParams(0, 1, 1f));
            currentRow.addView(filler);
        }
    }

    private LinearLayout buildGameCard(GameEntry g, boolean selected) {
        LinearLayout card = new LinearLayout(this);
        card.setOrientation(LinearLayout.VERTICAL);
        card.setPadding(dp(14), dp(12), dp(14), dp(12));
        card.setBackground(makeRoundedBg(
                selected ? "#172A46" : "#111827",
                selected ? "#3B82F6" : "#1F2937",
                12));

        // Top badge row
        LinearLayout top = new LinearLayout(this);
        top.setOrientation(LinearLayout.HORIZONTAL);
        top.setGravity(Gravity.CENTER_VERTICAL);

        TextView badge = new TextView(this);
        badge.setText(g.peValid ? "PE32+ x86-64" : "NON-PE");
        badge.setTextColor(Color.parseColor(g.peValid ? "#86EFAC" : "#FCA5A5"));
        badge.setTextSize(TypedValue.COMPLEX_UNIT_SP, 9.5f);
        badge.setTypeface(Typeface.DEFAULT_BOLD);
        badge.setPadding(dp(7), dp(2), dp(7), dp(2));
        badge.setBackground(makeRoundedBg(g.peValid ? "#052E16" : "#450A0A", g.peValid ? "#22C55E" : "#EF4444", 6));
        top.addView(badge);

        View sp = new View(this);
        sp.setLayoutParams(new LinearLayout.LayoutParams(0, 1, 1f));
        top.addView(sp);

        if (selected) {
            TextView sel = new TextView(this);
            sel.setText("TERPILIH");
            sel.setTextColor(Color.parseColor("#60A5FA"));
            sel.setTextSize(TypedValue.COMPLEX_UNIT_SP, 9.5f);
            sel.setTypeface(Typeface.DEFAULT_BOLD);
            top.addView(sel);
        }
        card.addView(top);

        TextView name = new TextView(this);
        name.setText(g.title);
        name.setTextColor(Color.parseColor("#F8FAFC"));
        name.setTextSize(TypedValue.COMPLEX_UNIT_SP, 15);
        name.setTypeface(Typeface.DEFAULT_BOLD);
        name.setPadding(0, dp(8), 0, dp(2));
        card.addView(name);

        TextView info = new TextView(this);
        info.setText(String.format(
                Locale.US,
                "%s (%.1f MB)  •  %d file aset\n%s",
                g.exe.getName(),
                g.exeBytes / (1024.0 * 1024.0),
                g.assetCount,
                g.folder.getAbsolutePath()
        ));
        info.setTextColor(Color.parseColor("#94A3B8"));
        info.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10.5f);
        card.addView(info);

        card.setOnClickListener(v -> {
            selectedGameDir = g.folder.getAbsolutePath();
            selectedExePath = g.exe.getAbsolutePath();
            saveConfig();
            renderCurrentTab();
        });
        return card;
    }

    private void renderDriversTab() {
        LinearLayout header = new LinearLayout(this);
        header.setOrientation(LinearLayout.HORIZONTAL);
        header.setGravity(Gravity.CENTER_VERTICAL);
        header.setPadding(0, 0, 0, dp(12));

        TextView title = new TextView(this);
        title.setText("DRIVER GPU VULKAN (ADRENO / TURNIP)");
        title.setTextColor(Color.parseColor("#F8FAFC"));
        title.setTextSize(TypedValue.COMPLEX_UNIT_SP, 15);
        title.setTypeface(Typeface.DEFAULT_BOLD);
        title.setLayoutParams(new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));
        header.addView(title);

        Button importBtn = makeButton("+ IMPORT DRIVER (.SO / .ZIP)", "#2563EB", "#FFFFFF");
        importBtn.setOnClickListener(v -> openFilePicker(REQ_PICK_DRIVER));
        header.addView(importBtn);
        mainContentArea.addView(header);

        List<String> drivers = new ArrayList<>();
        drivers.add(SYSTEM_DRIVER);
        File[] files = driversDir.listFiles();
        if (files != null) {
            Arrays.sort(files, Comparator.comparing(File::getName));
            for (File f : files) {
                if (f.isFile()) drivers.add(f.getName());
            }
        }

        for (String name : drivers) {
            boolean active = name.equals(selectedDriver);
            LinearLayout row = makeCard();
            LinearLayout.LayoutParams lp = (LinearLayout.LayoutParams) row.getLayoutParams();
            lp.bottomMargin = dp(8);
            row.setLayoutParams(lp);
            row.setBackground(makeRoundedBg(
                    active ? "#172A46" : "#111827",
                    active ? "#3B82F6" : "#1F2937",
                    10));

            TextView tv = new TextView(this);
            tv.setText((active ? "●  " : "○  ") + name);
            tv.setTextColor(Color.parseColor(active ? "#93C5FD" : "#E2E8F0"));
            tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13.5f);
            tv.setTypeface(active ? Typeface.DEFAULT_BOLD : Typeface.DEFAULT);
            row.addView(tv);

            TextView sub = new TextView(this);
            sub.setText(name.equals(SYSTEM_DRIVER)
                    ? "Driver Qualcomm Adreno bawaan sistem (disarankan untuk Snapdragon 8 Elite / Adreno 830)"
                    : "Driver Vulkan kustom di " + new File(driversDir, name).getAbsolutePath());
            sub.setTextColor(Color.parseColor("#94A3B8"));
            sub.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11);
            sub.setPadding(0, dp(3), 0, 0);
            row.addView(sub);

            row.setOnClickListener(v -> {
                selectedDriver = name;
                saveConfig();
                renderCurrentTab();
            });
            mainContentArea.addView(row);
        }
    }

    private void renderDeviceTab() {
        TextView title = new TextView(this);
        title.setText("DIAGNOSTIK SPEK HP & KESIAPAN EMULASI");
        title.setTextColor(Color.parseColor("#F8FAFC"));
        title.setTextSize(TypedValue.COMPLEX_UNIT_SP, 15);
        title.setTypeface(Typeface.DEFAULT_BOLD);
        title.setPadding(0, 0, 0, dp(12));
        mainContentArea.addView(title);

        boolean page4k = (pageSizeBytes == 4096);
        boolean vulkan12 = (vulkanMajor > 1) || (vulkanMajor == 1 && vulkanMinor >= 2);

        LinearLayout verdictCard = makeCard();
        TextView vTitle = new TextView(this);
        vTitle.setText(computeShortVerdict());
        vTitle.setTextColor(Color.parseColor(page4k && totalRamGb >= 11.5 ? "#86EFAC" : "#FCD34D"));
        vTitle.setTextSize(TypedValue.COMPLEX_UNIT_SP, 16);
        vTitle.setTypeface(Typeface.DEFAULT_BOLD);
        verdictCard.addView(vTitle);

        TextView vBody = new TextView(this);
        vBody.setText(String.format(
                Locale.US,
                "• Kernel Page Size: %d bytes (%s untuk FEXCore)\n"
                        + "• RAM Total: %.1f GB (Tersedia %.1f GB)\n"
                        + "• Vulkan API: %s (%s untuk Timeline Semaphore & Bindless)\n"
                        + "• SoC / CPU: %s (%d cores)\n"
                        + "• Storage Bebas: %.1f GB dari %.1f GB",
                pageSizeBytes,
                page4k ? "4 KiB — WAJIB TERPENUHI" : "TIDAK KOMPATIBEL",
                totalRamGb,
                availRamGb,
                vulkanVersionStr,
                vulkan12 ? "OK" : "KURANG",
                Build.VERSION.SDK_INT >= 31 ? Build.SOC_MODEL : Build.HARDWARE,
                cpuCores,
                freeStorageGb,
                totalStorageGb
        ));
        vBody.setTextColor(Color.parseColor("#CBD5E1"));
        vBody.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        vBody.setPadding(0, dp(8), 0, 0);
        verdictCard.addView(vBody);
        mainContentArea.addView(verdictCard);

        // Visual RAM usage bar
        double usedRam = Math.max(0.0, totalRamGb - availRamGb);
        float ramRatio = totalRamGb > 0 ? (float) (usedRam / totalRamGb) : 0f;
        mainContentArea.addView(makeMeterCard(
                String.format(Locale.US, "MEMORI RAM  (%.1f / %.1f GB terpakai)", usedRam, totalRamGb),
                ramRatio,
                "#3B82F6"));

        // Visual Storage bar
        double usedStorage = Math.max(0.0, totalStorageGb - freeStorageGb);
        float storageRatio = totalStorageGb > 0 ? (float) (usedStorage / totalStorageGb) : 0f;
        mainContentArea.addView(makeMeterCard(
                String.format(Locale.US, "STORAGE INTERNAL  (%.1f GB bebas dari %.1f GB)", freeStorageGb, totalStorageGb),
                storageRatio,
                "#22C55E"));
    }

    private LinearLayout makeMeterCard(String label, float ratio, String barHex) {
        LinearLayout card = makeCard();
        LinearLayout.LayoutParams lp = (LinearLayout.LayoutParams) card.getLayoutParams();
        lp.topMargin = dp(10);
        card.setLayoutParams(lp);

        TextView tv = new TextView(this);
        tv.setText(label);
        tv.setTextColor(Color.parseColor("#E2E8F0"));
        tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        tv.setPadding(0, 0, 0, dp(8));
        card.addView(tv);

        LinearLayout track = new LinearLayout(this);
        track.setOrientation(LinearLayout.HORIZONTAL);
        track.setBackground(makeRoundedBg("#0B0F17", "#1E293B", 6));
        track.setLayoutParams(new LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, dp(12)));

        float clamped = Math.max(0.02f, Math.min(1.0f, ratio));
        View fill = new View(this);
        fill.setBackground(makeRoundedBg(barHex, barHex, 6));
        fill.setLayoutParams(new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.MATCH_PARENT, clamped));
        track.addView(fill);

        if (clamped < 1.0f) {
            View rest = new View(this);
            rest.setLayoutParams(new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.MATCH_PARENT, 1.0f - clamped));
            track.addView(rest);
        }
        card.addView(track);
        return card;
    }

    private String computeShortVerdict() {
        if (pageSizeBytes != 4096) {
            return "TIDAK KOMPATIBEL (KERNEL " + (pageSizeBytes / 1024) + " KiB)";
        }
        boolean vk12 = (vulkanMajor > 1) || (vulkanMajor == 1 && vulkanMinor >= 2);
        if (!vk12 || totalRamGb < 7.5) {
            return "SPEK DI BAWAH TARGET";
        }
        if (totalRamGb >= 11.5) {
            return "OPTIMAL • SIAP MAKAN GAME TARGET";
        }
        return "TERBATAS • PERLU TUNING MEMORI";
    }

    private List<GameEntry> scanGameFolders() {
        Set<File> roots = new LinkedHashSet<>();
        roots.add(titlesDir);
        File sdGames = new File(Environment.getExternalStorageDirectory(), "VIXemu/Games");
        if (sdGames.isDirectory()) roots.add(sdGames);
        File sdTitles = new File(Environment.getExternalStorageDirectory(), "VIXemu/titles");
        if (sdTitles.isDirectory()) roots.add(sdTitles);
        for (String p : registeredFolders) {
            File f = new File(p);
            if (f.isDirectory()) roots.add(f);
        }

        List<GameEntry> out = new ArrayList<>();
        Set<String> seenExes = new LinkedHashSet<>();
        for (File root : roots) {
            scanDirForGames(root, 0, out, seenExes);
        }
        out.sort(Comparator.comparing(g -> g.title.toLowerCase(Locale.US)));

        if ((selectedExePath == null || selectedExePath.isEmpty()) && !out.isEmpty()) {
            selectedGameDir = out.get(0).folder.getAbsolutePath();
            selectedExePath = out.get(0).exe.getAbsolutePath();
            saveConfig();
        }
        return out;
    }

    private void scanDirForGames(File dir, int depth, List<GameEntry> out, Set<String> seenExes) {
        if (depth > 2 || !dir.isDirectory() || !dir.canRead()) return;
        File[] children = dir.listFiles();
        if (children == null) return;

        File bestExe = null;
        int assets = 0;
        for (File child : children) {
            if (child.isFile()) {
                String lower = child.getName().toLowerCase(Locale.US);
                if (lower.endsWith(".exe")) {
                    if (bestExe == null || child.length() > bestExe.length()) {
                        bestExe = child;
                    }
                } else {
                    assets++;
                }
            } else if (child.isDirectory()) {
                assets++;
            }
        }
        if (bestExe != null && seenExes.add(bestExe.getAbsolutePath())) {
            GameEntry e = new GameEntry();
            e.folder = dir;
            e.exe = bestExe;
            e.title = dir.equals(titlesDir) ? stripExt(bestExe.getName()) : dir.getName();
            e.assetCount = assets;
            e.exeBytes = bestExe.length();
            e.peValid = isValidAmd64Pe(bestExe);
            out.add(e);
        }
        for (File child : children) {
            if (child.isDirectory()) {
                scanDirForGames(child, depth + 1, out, seenExes);
            }
        }
    }

    private GameEntry findSelectedGame(List<GameEntry> games) {
        for (GameEntry g : games) {
            if (g.exe.getAbsolutePath().equals(selectedExePath)) return g;
        }
        return games.isEmpty() ? null : games.get(0);
    }

    private String stripExt(String name) {
        int dot = name.lastIndexOf('.');
        return dot > 0 ? name.substring(0, dot) : name;
    }

    /** Reads only the first 4 KiB header to check MZ + PE + AMD64 (0x8664). */
    private boolean isValidAmd64Pe(File file) {
        byte[] hdr = new byte[4096];
        try (FileInputStream fis = new FileInputStream(file)) {
            int n = fis.read(hdr);
            if (n < 0x40 || hdr[0] != 'M' || hdr[1] != 'Z') return false;
            int peOff = (hdr[0x3C] & 0xFF)
                    | ((hdr[0x3D] & 0xFF) << 8)
                    | ((hdr[0x3E] & 0xFF) << 16)
                    | ((hdr[0x3F] & 0xFF) << 24);
            if (peOff < 0 || peOff + 6 > n) return false;
            if (hdr[peOff] != 'P' || hdr[peOff + 1] != 'E' || hdr[peOff + 2] != 0 || hdr[peOff + 3] != 0) {
                return false;
            }
            int machine = (hdr[peOff + 4] & 0xFF) | ((hdr[peOff + 5] & 0xFF) << 8);
            return machine == 0x8664;
        } catch (Exception ignored) {
            return false;
        }
    }

    private void openFolderPicker() {
        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE);
        intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION);
        startActivityForResult(intent, REQ_PICK_GAME_FOLDER);
    }

    private void openFilePicker(int reqCode) {
        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        intent.setType("*/*");
        startActivityForResult(intent, reqCode);
    }

    private void requestAllFilesAccess() {
        if (Build.VERSION.SDK_INT >= 30) {
            try {
                Intent intent = new Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION);
                intent.setData(Uri.parse("package:" + getPackageName()));
                startActivity(intent);
            } catch (Exception e) {
                startActivity(new Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION));
            }
        }
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (resultCode != RESULT_OK || data == null || data.getData() == null) return;
        Uri uri = data.getData();

        if (requestCode == REQ_PICK_GAME_FOLDER) {
            try {
                getContentResolver().takePersistableUriPermission(
                        uri, Intent.FLAG_GRANT_READ_URI_PERMISSION);
            } catch (Exception ignored) {
            }
            String resolved = resolveTreeUriToPath(uri);
            if (resolved != null) {
                registeredFolders.add(resolved);
                saveConfig();
                renderCurrentTab();
                Toast.makeText(this, "Folder game ditambahkan: " + resolved, Toast.LENGTH_LONG).show();
            } else {
                Toast.makeText(this, "Pilih folder di penyimpanan internal (/sdcard/...)", Toast.LENGTH_LONG).show();
            }
        } else if (requestCode == REQ_PICK_DRIVER) {
            String name = queryDisplayName(uri);
            File dst = new File(driversDir, name);
            if (copyUriToFile(uri, dst)) {
                selectedDriver = name;
                saveConfig();
                renderCurrentTab();
                Toast.makeText(this, "Driver diimpor: " + name, Toast.LENGTH_SHORT).show();
            }
        }
    }

    private String resolveTreeUriToPath(Uri treeUri) {
        try {
            String docId = DocumentsContract.getTreeDocumentId(treeUri);
            String[] parts = docId.split(":", 2);
            if (parts.length == 2 && "primary".equalsIgnoreCase(parts[0])) {
                return new File(Environment.getExternalStorageDirectory(), parts[1]).getAbsolutePath();
            }
            if (parts.length == 2) {
                return "/storage/" + parts[0] + "/" + parts[1];
            }
        } catch (Exception ignored) {
        }
        return null;
    }

    private String queryDisplayName(Uri uri) {
        String fallback = "driver_" + System.currentTimeMillis();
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
            Toast.makeText(this, "Gagal menyalin: " + e.getMessage(), Toast.LENGTH_LONG).show();
            return false;
        }
    }

    private void loadSavedConfig() {
        if (!configFile.isFile()) return;
        try (FileInputStream fis = new FileInputStream(configFile)) {
            byte[] data = new byte[(int) Math.min(configFile.length(), 32768)];
            int n = fis.read(data);
            if (n <= 0) return;
            String text = new String(data, 0, n, StandardCharsets.UTF_8);
            for (String line : text.split("\n")) {
                int eq = line.indexOf('=');
                if (eq <= 0) continue;
                String k = line.substring(0, eq).trim();
                String v = line.substring(eq + 1).trim();
                if ("game_dir".equals(k)) selectedGameDir = v;
                if ("exe".equals(k)) selectedExePath = v;
                if ("driver".equals(k) && !v.isEmpty()) selectedDriver = v;
                if ("folder".equals(k) && !v.isEmpty()) registeredFolders.add(v);
            }
        } catch (Exception ignored) {
        }
    }

    private void saveConfig() {
        StringBuilder sb = new StringBuilder();
        sb.append("game_dir=").append(selectedGameDir == null ? "" : selectedGameDir).append('\n');
        sb.append("exe=").append(selectedExePath == null ? "" : selectedExePath).append('\n');
        sb.append("driver=").append(selectedDriver == null ? SYSTEM_DRIVER : selectedDriver).append('\n');
        for (String folder : registeredFolders) {
            sb.append("folder=").append(folder).append('\n');
        }
        try (FileOutputStream fos = new FileOutputStream(configFile)) {
            fos.write(sb.toString().getBytes(StandardCharsets.UTF_8));
        } catch (Exception ignored) {
        }
    }

    private void launchNativeHost() {
        saveConfig();
        startActivity(new Intent(this, NativeActivity.class));
    }

    private LinearLayout makeCard() {
        LinearLayout card = new LinearLayout(this);
        card.setOrientation(LinearLayout.VERTICAL);
        card.setPadding(dp(14), dp(12), dp(14), dp(12));
        card.setBackground(makeRoundedBg("#111827", "#1F2937", 12));
        card.setLayoutParams(new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT));
        return card;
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
