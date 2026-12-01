package com.victory.android;

import android.app.Activity;
import android.app.ActivityManager;
import android.app.NativeActivity;
import android.content.ContentValues;
import android.content.Intent;
import android.content.pm.FeatureInfo;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.Color;
import android.graphics.Outline;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Environment;
import android.os.StatFs;
import android.provider.DocumentsContract;
import android.provider.MediaStore;
import android.provider.OpenableColumns;
import android.provider.Settings;
import android.system.Os;
import android.system.OsConstants;
import android.text.TextUtils;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.View;
import android.view.ViewOutlineProvider;
import android.widget.FrameLayout;
import android.widget.HorizontalScrollView;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.Switch;
import android.widget.TextView;
import android.widget.Toast;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.text.SimpleDateFormat;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Comparator;
import java.util.Date;
import java.util.HashMap;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import java.util.zip.ZipEntry;
import java.util.zip.ZipInputStream;

/**
 * VIXemu Console Game Launcher.
 *
 * Clean dark-surface game launcher with three top-level tabs:
 * - Games: Hero showcase + cover-art library pulling real artwork directly from
 *   each game folder (zero-copy G:\ mount, no multi-GB copies).
 * - Settings: GPU driver selector, FEXCore JIT options, storage access, and
 *   in-app runtime log viewer with one-tap export to Android Downloads.
 * - About: Build details, live device hardware readout, and project links.
 */
public class LauncherActivity extends Activity {

    private static final int REQ_PICK_GAME_FOLDER = 1001;
    private static final int REQ_PICK_DRIVER = 1002;
    private static final int REQ_EXPORT_LOG_DOC = 1003;
    private static final String SYSTEM_DRIVER = "System Adreno Vulkan (Default)";
    private static final String GITHUB_URL = "https://github.com/zaidanfaiz/VIXemu";

    // Palette — restrained obsidian/slate console UI
    private static final int COL_BG = 0xFF0B0D12;
    private static final int COL_SURFACE = 0xFF12161F;
    private static final int COL_CARD = 0xFF171C27;
    private static final int COL_CARD_ACTIVE = 0xFF1D2433;
    private static final int COL_BORDER = 0xFF252D3D;
    private static final int COL_ACCENT = 0xFF3B82F6;
    private static final int COL_PLAY = 0xFF10B981;
    private static final int COL_TEXT = 0xFFF3F5F9;
    private static final int COL_SUBTEXT = 0xFF94A3B8;
    private static final int COL_MUTED = 0xFF64748B;
    private static final int COL_WARN = 0xFFF59E0B;

    private enum Tab { GAMES, SETTINGS, ABOUT }

    private static class GameEntry {
        String title;
        File folder;
        File exe;
        File coverImage;
        int assetCount;
        long exeBytes;
        boolean peValid;
    }

    private File victoryDir;
    private File titlesDir;
    private File driversDir;
    private File configFile;
    private File logFile;

    private Tab currentTab = Tab.GAMES;
    private final Set<String> registeredFolders = new LinkedHashSet<>();
    private final Map<String, Bitmap> coverCache = new HashMap<>();

    private String selectedGameDir = "";
    private String selectedExePath = "";
    private String selectedDriver = SYSTEM_DRIVER;
    private String selectedDriverSo = "";
    private boolean fexMultiblock = true;

    // Navigation buttons + main body container
    private TextView tabGamesBtn;
    private TextView tabSettingsBtn;
    private TextView tabAboutBtn;
    private LinearLayout contentContainer;

    // Hardware telemetry
    private long pageSizeBytes;
    private double totalRamGb;
    private double availRamGb;
    private double totalStorageGb;
    private double freeStorageGb;
    private int cpuCores;
    private String vulkanVersionStr;
    private int vulkanMajor;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);

        victoryDir = new File(getFilesDir(), "victory");
        titlesDir = new File(victoryDir, "titles");
        driversDir = new File(victoryDir, "drivers");
        configFile = new File(victoryDir, "launcher.cfg");
        logFile = new File(victoryDir, "vixemu.log");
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

    // -------------------------------------------------------------------------
    // Root shell: clean top navigation bar + scrollable main viewport
    // -------------------------------------------------------------------------

    private View buildRootShell() {
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setBackgroundColor(COL_BG);

        // Top app bar
        LinearLayout topBar = new LinearLayout(this);
        topBar.setOrientation(LinearLayout.HORIZONTAL);
        topBar.setGravity(Gravity.CENTER_VERTICAL);
        topBar.setBackgroundColor(COL_SURFACE);
        topBar.setPadding(dp(20), dp(14), dp(20), dp(14));

        // Brand mark
        LinearLayout brand = new LinearLayout(this);
        brand.setOrientation(LinearLayout.HORIZONTAL);
        brand.setGravity(Gravity.CENTER_VERTICAL);

        View accentDot = new View(this);
        accentDot.setBackground(roundedRect(COL_ACCENT, 0, dp(4)));
        LinearLayout.LayoutParams dotLp = new LinearLayout.LayoutParams(dp(10), dp(10));
        dotLp.rightMargin = dp(10);
        brand.addView(accentDot, dotLp);

        TextView brandName = new TextView(this);
        brandName.setText("VIXemu");
        brandName.setTextColor(COL_TEXT);
        brandName.setTextSize(TypedValue.COMPLEX_UNIT_SP, 18);
        brandName.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        brand.addView(brandName);

        LinearLayout.LayoutParams brandLp = new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f);
        topBar.addView(brand, brandLp);

        // Segmented top tabs: Games | Settings | About
        LinearLayout tabStrip = new LinearLayout(this);
        tabStrip.setOrientation(LinearLayout.HORIZONTAL);
        tabStrip.setBackground(roundedRect(COL_BG, COL_BORDER, dp(10)));
        tabStrip.setPadding(dp(4), dp(4), dp(4), dp(4));

        tabGamesBtn = makeTopTab("Games", Tab.GAMES);
        tabSettingsBtn = makeTopTab("Settings", Tab.SETTINGS);
        tabAboutBtn = makeTopTab("About", Tab.ABOUT);
        tabStrip.addView(tabGamesBtn);
        tabStrip.addView(tabSettingsBtn);
        tabStrip.addView(tabAboutBtn);

        topBar.addView(tabStrip);
        root.addView(topBar, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT));

        // Hairline divider
        View divider = new View(this);
        divider.setBackgroundColor(COL_BORDER);
        root.addView(divider, new LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, dp(1)));

        ScrollView scroll = new ScrollView(this);
        scroll.setFillViewport(true);
        scroll.setBackgroundColor(COL_BG);

        contentContainer = new LinearLayout(this);
        contentContainer.setOrientation(LinearLayout.VERTICAL);
        contentContainer.setPadding(dp(20), dp(18), dp(20), dp(28));
        scroll.addView(contentContainer, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT));

        root.addView(scroll, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, 0, 1f));

        return root;
    }

    private TextView makeTopTab(String label, final Tab target) {
        TextView tv = new TextView(this);
        tv.setText(label);
        tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13);
        tv.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        tv.setPadding(dp(16), dp(8), dp(16), dp(8));
        tv.setGravity(Gravity.CENTER);
        tv.setOnClickListener(v -> {
            currentTab = target;
            renderCurrentTab();
        });
        return tv;
    }

    private void updateTabStyles() {
        styleTab(tabGamesBtn, currentTab == Tab.GAMES);
        styleTab(tabSettingsBtn, currentTab == Tab.SETTINGS);
        styleTab(tabAboutBtn, currentTab == Tab.ABOUT);
    }

    private void styleTab(TextView tv, boolean active) {
        tv.setBackground(active ? roundedRect(COL_CARD_ACTIVE, COL_BORDER, dp(7)) : null);
        tv.setTextColor(active ? COL_TEXT : COL_SUBTEXT);
    }

    private void renderCurrentTab() {
        if (contentContainer == null) return;
        updateTabStyles();
        contentContainer.removeAllViews();
        switch (currentTab) {
            case GAMES:
                renderGamesTab();
                break;
            case SETTINGS:
                renderSettingsTab();
                break;
            case ABOUT:
                renderAboutTab();
                break;
        }
    }

    // -------------------------------------------------------------------------
    // TAB 1: GAMES (Hero with folder artwork + Cover-art library shelf)
    // -------------------------------------------------------------------------

    private void renderGamesTab() {
        List<GameEntry> games = scanGameLibrary();
        GameEntry selected = resolveSelectedGame(games);

        // Storage permission banner (only shown when needed on Android 11+)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && !Environment.isExternalStorageManager()) {
            LinearLayout permBar = new LinearLayout(this);
            permBar.setOrientation(LinearLayout.HORIZONTAL);
            permBar.setGravity(Gravity.CENTER_VERTICAL);
            permBar.setBackground(roundedRect(0xFF1E1B16, 0xFF4A3B1F, dp(10)));
            permBar.setPadding(dp(14), dp(10), dp(14), dp(10));

            TextView permTxt = new TextView(this);
            permTxt.setText("All-files access is disabled. Enable it to mount game folders zero-copy.");
            permTxt.setTextColor(0xFFFDE68A);
            permTxt.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
            permBar.addView(permTxt, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));

            TextView grantBtn = makeActionButton("Grant", COL_WARN, 0xFF0B0D12);
            grantBtn.setOnClickListener(v -> requestAllFilesPermission());
            permBar.addView(grantBtn);

            LinearLayout.LayoutParams pLp = new LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
            pLp.bottomMargin = dp(14);
            contentContainer.addView(permBar, pLp);
        }

        // Hero Banner
        contentContainer.addView(buildHeroCard(selected));

        // Library header row
        LinearLayout headerRow = new LinearLayout(this);
        headerRow.setOrientation(LinearLayout.HORIZONTAL);
        headerRow.setGravity(Gravity.CENTER_VERTICAL);
        LinearLayout.LayoutParams hLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        hLp.topMargin = dp(20);
        hLp.bottomMargin = dp(12);

        TextView libTitle = new TextView(this);
        libTitle.setText(String.format(Locale.US, "Library (%d)", games.size()));
        libTitle.setTextColor(COL_TEXT);
        libTitle.setTextSize(TypedValue.COMPLEX_UNIT_SP, 15);
        libTitle.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        headerRow.addView(libTitle, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));

        TextView addBtn = makeActionButton("+ Add Folder", COL_CARD, COL_TEXT);
        addBtn.setBackground(roundedRect(COL_CARD, COL_BORDER, dp(8)));
        addBtn.setOnClickListener(v -> pickGameFolder());
        headerRow.addView(addBtn);

        contentContainer.addView(headerRow, hLp);

        if (games.isEmpty()) {
            contentContainer.addView(buildEmptyLibraryCard());
        } else {
            HorizontalScrollView shelf = new HorizontalScrollView(this);
            shelf.setHorizontalScrollBarEnabled(false);

            LinearLayout row = new LinearLayout(this);
            row.setOrientation(LinearLayout.HORIZONTAL);
            for (GameEntry g : games) {
                boolean isSelected = selected != null
                        && selected.folder.getAbsolutePath().equals(g.folder.getAbsolutePath());
                row.addView(buildGamePosterCard(g, isSelected));
            }
            shelf.addView(row);
            contentContainer.addView(shelf, new LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT));
        }
    }

    private View buildHeroCard(GameEntry selected) {
        FrameLayout hero = new FrameLayout(this);
        hero.setBackground(roundedRect(COL_CARD, COL_BORDER, dp(14)));
        clipRounded(hero, dp(14));

        // Optional real artwork backdrop from the game folder
        if (selected != null && selected.coverImage != null) {
            Bitmap bmp = decodeCoverBitmap(selected.coverImage, 900);
            if (bmp != null) {
                ImageView bg = new ImageView(this);
                bg.setImageBitmap(bmp);
                bg.setScaleType(ImageView.ScaleType.CENTER_CROP);
                hero.addView(bg, new FrameLayout.LayoutParams(
                        FrameLayout.LayoutParams.MATCH_PARENT, dp(220)));
            }
        }

        // Smooth dark scrim so typography stays legible over any cover art
        View scrim = new View(this);
        GradientDrawable grad = new GradientDrawable(
                GradientDrawable.Orientation.TOP_BOTTOM,
                new int[] { 0x550B0D12, 0xCC0B0D12, 0xF50B0D12 });
        scrim.setBackground(grad);
        hero.addView(scrim, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, dp(220)));

        // Foreground info + Play CTA
        LinearLayout fg = new LinearLayout(this);
        fg.setOrientation(LinearLayout.VERTICAL);
        fg.setGravity(Gravity.BOTTOM);
        fg.setPadding(dp(20), dp(20), dp(20), dp(20));

        TextView kicker = new TextView(this);
        kicker.setText(selected != null ? "READY TO LAUNCH" : "FEXCORE + VULKAN 1.2 HOST");
        kicker.setTextColor(selected != null ? COL_PLAY : COL_ACCENT);
        kicker.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11);
        kicker.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        fg.addView(kicker);

        TextView titleTv = new TextView(this);
        titleTv.setText(selected != null ? selected.title : "No Game Selected");
        titleTv.setTextColor(COL_TEXT);
        titleTv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 24);
        titleTv.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        titleTv.setMaxLines(1);
        titleTv.setEllipsize(TextUtils.TruncateAt.END);
        LinearLayout.LayoutParams tLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        tLp.topMargin = dp(4);
        fg.addView(titleTv, tLp);

        TextView metaTv = new TextView(this);
        if (selected != null) {
            String exeInfo = selected.exe != null
                    ? String.format(Locale.US, "%s (%.1f MB) · %d files · G:\\ mount",
                            selected.exe.getName(),
                            selected.exeBytes / (1024.0 * 1024.0),
                            selected.assetCount)
                    : "No .exe detected in folder";
            metaTv.setText(exeInfo);
        } else {
            metaTv.setText("Add a game folder to mount it as G:\\, or tap Play to run the FEXCore x86-64 self-test.");
        }
        metaTv.setTextColor(COL_SUBTEXT);
        metaTv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        metaTv.setMaxLines(2);
        LinearLayout.LayoutParams mLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        mLp.topMargin = dp(4);
        mLp.bottomMargin = dp(16);
        fg.addView(metaTv, mLp);

        LinearLayout actions = new LinearLayout(this);
        actions.setOrientation(LinearLayout.HORIZONTAL);
        actions.setGravity(Gravity.CENTER_VERTICAL);

        TextView playBtn = makeActionButton(selected != null ? "Play" : "Run Self-Test", COL_PLAY, 0xFF062016);
        playBtn.setPadding(dp(26), dp(11), dp(26), dp(11));
        playBtn.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14);
        playBtn.setOnClickListener(v -> launchRuntime());
        actions.addView(playBtn);

        TextView logsQuick = makeActionButton("Logs", COL_CARD, COL_TEXT);
        logsQuick.setBackground(roundedRect(0xAA171C27, COL_BORDER, dp(8)));
        logsQuick.setPadding(dp(18), dp(11), dp(18), dp(11));
        LinearLayout.LayoutParams lqLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        lqLp.leftMargin = dp(10);
        logsQuick.setOnClickListener(v -> {
            currentTab = Tab.SETTINGS;
            renderCurrentTab();
        });
        actions.addView(logsQuick, lqLp);

        if (selected != null) {
            TextView rmBtn = makeActionButton("Remove", COL_CARD, COL_SUBTEXT);
            rmBtn.setBackground(roundedRect(0xAA171C27, COL_BORDER, dp(8)));
            rmBtn.setPadding(dp(14), dp(11), dp(14), dp(11));
            LinearLayout.LayoutParams rmLp = new LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
            rmLp.leftMargin = dp(10);
            final String folderToRemove = selected.folder.getAbsolutePath();
            rmBtn.setOnClickListener(v -> {
                registeredFolders.remove(folderToRemove);
                if (folderToRemove.equals(selectedGameDir)) {
                    selectedGameDir = "";
                    selectedExePath = "";
                }
                saveConfig();
                renderCurrentTab();
            });
            actions.addView(rmBtn, rmLp);
        }

        fg.addView(actions);
        hero.addView(fg, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, dp(220)));

        return hero;
    }

    private View buildGamePosterCard(final GameEntry g, boolean active) {
        LinearLayout card = new LinearLayout(this);
        card.setOrientation(LinearLayout.VERTICAL);
        card.setBackground(roundedRect(active ? COL_CARD_ACTIVE : COL_CARD,
                active ? COL_ACCENT : COL_BORDER, dp(12)));
        clipRounded(card, dp(12));

        // Cover art area (156dp x 190dp)
        FrameLayout artBox = new FrameLayout(this);
        artBox.setBackgroundColor(0xFF0F131C);

        Bitmap bmp = g.coverImage != null ? decodeCoverBitmap(g.coverImage, 420) : null;
        if (bmp != null) {
            ImageView iv = new ImageView(this);
            iv.setImageBitmap(bmp);
            iv.setScaleType(ImageView.ScaleType.CENTER_CROP);
            artBox.addView(iv, new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));
        } else {
            // Clean typographic monogram fallback (no emojis)
            TextView mono = new TextView(this);
            String initials = makeInitials(g.title);
            mono.setText(initials);
            mono.setTextColor(0xFF334155);
            mono.setTextSize(TypedValue.COMPLEX_UNIT_SP, 34);
            mono.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
            mono.setGravity(Gravity.CENTER);
            artBox.addView(mono, new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));
        }

        // Small status pill in top-right of cover
        TextView badge = new TextView(this);
        badge.setText(g.peValid ? "x64 PE" : "DIR");
        badge.setTextColor(g.peValid ? 0xFFA7F3D0 : COL_SUBTEXT);
        badge.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10);
        badge.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        badge.setBackground(roundedRect(0xCC0B0D12, COL_BORDER, dp(6)));
        badge.setPadding(dp(7), dp(3), dp(7), dp(3));
        FrameLayout.LayoutParams bLp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT, FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP | Gravity.END);
        bLp.setMargins(dp(8), dp(8), dp(8), dp(8));
        artBox.addView(badge, bLp);

        card.addView(artBox, new LinearLayout.LayoutParams(dp(156), dp(176)));

        // Footer label
        LinearLayout info = new LinearLayout(this);
        info.setOrientation(LinearLayout.VERTICAL);
        info.setPadding(dp(10), dp(10), dp(10), dp(10));

        TextView name = new TextView(this);
        name.setText(g.title);
        name.setTextColor(COL_TEXT);
        name.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13);
        name.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        name.setMaxLines(1);
        name.setEllipsize(TextUtils.TruncateAt.END);
        info.addView(name);

        TextView sub = new TextView(this);
        sub.setText(g.exe != null ? g.exe.getName() : "No .exe");
        sub.setTextColor(COL_MUTED);
        sub.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11);
        sub.setMaxLines(1);
        sub.setEllipsize(TextUtils.TruncateAt.END);
        info.addView(sub);

        card.addView(info);

        card.setOnClickListener(v -> {
            selectedGameDir = g.folder.getAbsolutePath();
            selectedExePath = g.exe != null ? g.exe.getAbsolutePath() : "";
            saveConfig();
            renderCurrentTab();
        });

        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(dp(156), LinearLayout.LayoutParams.WRAP_CONTENT);
        lp.rightMargin = dp(12);
        card.setLayoutParams(lp);
        return card;
    }

    private View buildEmptyLibraryCard() {
        LinearLayout box = new LinearLayout(this);
        box.setOrientation(LinearLayout.VERTICAL);
        box.setGravity(Gravity.CENTER);
        box.setBackground(roundedRect(COL_SURFACE, COL_BORDER, dp(12)));
        box.setPadding(dp(24), dp(28), dp(24), dp(28));

        TextView title = new TextView(this);
        title.setText("Your library is empty");
        title.setTextColor(COL_TEXT);
        title.setTextSize(TypedValue.COMPLEX_UNIT_SP, 15);
        title.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        box.addView(title);

        TextView desc = new TextView(this);
        desc.setText("Select a game folder via Add Folder or place folders under /sdcard/VIXemu/Games/. Cover images (.png/.jpg) inside each folder load automatically.");
        desc.setTextColor(COL_SUBTEXT);
        desc.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        desc.setGravity(Gravity.CENTER);
        LinearLayout.LayoutParams dLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        dLp.topMargin = dp(6);
        box.addView(desc, dLp);
        return box;
    }

    // -------------------------------------------------------------------------
    // TAB 2: SETTINGS (Graphics, FEXCore JIT, Storage, Live Logs & Download)
    // -------------------------------------------------------------------------

    private void renderSettingsTab() {
        // Section 1: Graphics & Drivers
        addSectionHeader("Graphics Driver");
        LinearLayout drvCard = makeSettingsCard();
        List<String> drivers = listAvailableDrivers();
        for (int i = 0; i < drivers.size(); i++) {
            final String d = drivers.get(i);
            boolean active = d.equals(selectedDriver);
            LinearLayout row = new LinearLayout(this);
            row.setOrientation(LinearLayout.HORIZONTAL);
            row.setGravity(Gravity.CENTER_VERTICAL);
            row.setPadding(dp(14), dp(12), dp(14), dp(12));
            if (active) row.setBackgroundColor(COL_CARD_ACTIVE);

            TextView name = new TextView(this);
            name.setText(d);
            name.setTextColor(active ? COL_TEXT : COL_SUBTEXT);
            name.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13);
            name.setTypeface(Typeface.SANS_SERIF, active ? Typeface.BOLD : Typeface.NORMAL);
            row.addView(name, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));

            TextView status = new TextView(this);
            status.setText(active ? "Active" : "Select");
            status.setTextColor(active ? COL_PLAY : COL_ACCENT);
            status.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
            status.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
            row.addView(status);

            row.setOnClickListener(v -> {
                selectedDriver = d;
                selectedDriverSo = SYSTEM_DRIVER.equals(d) ? "" : findDriverSoFor(d);
                saveConfig();
                renderCurrentTab();
            });
            drvCard.addView(row);
            if (i + 1 < drivers.size()) addHairline(drvCard);
        }

        addHairline(drvCard);
        LinearLayout importRow = new LinearLayout(this);
        importRow.setPadding(dp(14), dp(10), dp(14), dp(10));
        TextView importBtn = makeActionButton("Import Custom Turnip Driver (.zip / .so)", COL_CARD_ACTIVE, COL_TEXT);
        importBtn.setBackground(roundedRect(COL_CARD_ACTIVE, COL_BORDER, dp(8)));
        importBtn.setOnClickListener(v -> pickDriverFile());
        importRow.addView(importBtn);
        drvCard.addView(importRow);
        contentContainer.addView(drvCard);

        // Section 2: CPU & Emulation
        addSectionHeader("CPU & Emulation");
        LinearLayout cpuCard = makeSettingsCard();

        LinearLayout mbRow = new LinearLayout(this);
        mbRow.setOrientation(LinearLayout.HORIZONTAL);
        mbRow.setGravity(Gravity.CENTER_VERTICAL);
        mbRow.setPadding(dp(14), dp(12), dp(14), dp(12));

        LinearLayout mbLabels = new LinearLayout(this);
        mbLabels.setOrientation(LinearLayout.VERTICAL);
        TextView mbTitle = new TextView(this);
        mbTitle.setText("FEXCore Multiblock JIT");
        mbTitle.setTextColor(COL_TEXT);
        mbTitle.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13);
        mbTitle.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        mbLabels.addView(mbTitle);
        TextView mbSub = new TextView(this);
        mbSub.setText("Compile multiple basic blocks together for higher ARM64 throughput");
        mbSub.setTextColor(COL_MUTED);
        mbSub.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11);
        mbLabels.addView(mbSub);
        mbRow.addView(mbLabels, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));

        Switch mbSwitch = new Switch(this);
        mbSwitch.setChecked(fexMultiblock);
        mbSwitch.setOnCheckedChangeListener((btn, checked) -> {
            fexMultiblock = checked;
            saveConfig();
        });
        mbRow.addView(mbSwitch);
        cpuCard.addView(mbRow);

        addHairline(cpuCard);
        addKeyValueRow(cpuCard, "Kernel Page Size",
                pageSizeBytes == 4096 ? "4096 B (Compatible)" : pageSizeBytes + " B (Incompatible)",
                pageSizeBytes == 4096 ? COL_PLAY : COL_WARN);
        contentContainer.addView(cpuCard);

        // Section 3: Runtime Logs & Export (for standalone phone installs without USB)
        addSectionHeader("Runtime Logs");
        LinearLayout logCard = makeSettingsCard();
        logCard.setPadding(dp(14), dp(14), dp(14), dp(14));

        LinearLayout logActions = new LinearLayout(this);
        logActions.setOrientation(LinearLayout.HORIZONTAL);
        logActions.setGravity(Gravity.CENTER_VERTICAL);

        TextView dlBtn = makeActionButton("Download Log", COL_ACCENT, COL_TEXT);
        dlBtn.setOnClickListener(v -> exportLogToDownloads());
        logActions.addView(dlBtn);

        TextView refreshBtn = makeActionButton("Refresh", COL_CARD_ACTIVE, COL_TEXT);
        refreshBtn.setBackground(roundedRect(COL_CARD_ACTIVE, COL_BORDER, dp(8)));
        LinearLayout.LayoutParams rLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        rLp.leftMargin = dp(8);
        refreshBtn.setOnClickListener(v -> renderCurrentTab());
        logActions.addView(refreshBtn, rLp);

        TextView clearBtn = makeActionButton("Clear", COL_CARD_ACTIVE, COL_SUBTEXT);
        clearBtn.setBackground(roundedRect(COL_CARD_ACTIVE, COL_BORDER, dp(8)));
        LinearLayout.LayoutParams cLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        cLp.leftMargin = dp(8);
        clearBtn.setOnClickListener(v -> {
            if (logFile.exists()) {
                //noinspection ResultOfMethodCallIgnored
                logFile.delete();
            }
            Toast.makeText(this, "Log cleared", Toast.LENGTH_SHORT).show();
            renderCurrentTab();
        });
        logActions.addView(clearBtn, cLp);
        logCard.addView(logActions);

        TextView logPreview = new TextView(this);
        logPreview.setText(readLogTail(12000));
        logPreview.setTextColor(0xFFCBD5E1);
        logPreview.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11);
        logPreview.setTypeface(Typeface.MONOSPACE);
        logPreview.setBackground(roundedRect(COL_BG, COL_BORDER, dp(8)));
        logPreview.setPadding(dp(12), dp(10), dp(12), dp(10));
        logPreview.setTextIsSelectable(true);
        LinearLayout.LayoutParams lpLog = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        lpLog.topMargin = dp(12);
        logCard.addView(logPreview, lpLog);

        contentContainer.addView(logCard);
    }

    // -------------------------------------------------------------------------
    // TAB 3: ABOUT (App info, Hardware Telemetry, Open-Source Credits)
    // -------------------------------------------------------------------------

    private void renderAboutTab() {
        LinearLayout headerCard = makeSettingsCard();
        headerCard.setPadding(dp(18), dp(18), dp(18), dp(18));

        TextView appTitle = new TextView(this);
        appTitle.setText("VIXemu for Android");
        appTitle.setTextColor(COL_TEXT);
        appTitle.setTextSize(TypedValue.COMPLEX_UNIT_SP, 20);
        appTitle.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        headerCard.addView(appTitle);

        TextView subtitle = new TextView(this);
        subtitle.setText("Native single-process Xbox GDK compatibility layer for ARM64 Android powered by FEXCore JIT and Vulkan 1.2.");
        subtitle.setTextColor(COL_SUBTEXT);
        subtitle.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        LinearLayout.LayoutParams sLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        sLp.topMargin = dp(6);
        headerCard.addView(subtitle, sLp);

        LinearLayout metaRow = new LinearLayout(this);
        metaRow.setOrientation(LinearLayout.HORIZONTAL);
        LinearLayout.LayoutParams mLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        mLp.topMargin = dp(14);
        TextView ghBtn = makeActionButton("Open GitHub Repo", COL_CARD_ACTIVE, COL_TEXT);
        ghBtn.setBackground(roundedRect(COL_CARD_ACTIVE, COL_BORDER, dp(8)));
        ghBtn.setOnClickListener(v -> {
            try {
                startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse(GITHUB_URL)));
            } catch (Exception ignored) {
                Toast.makeText(this, GITHUB_URL, Toast.LENGTH_LONG).show();
            }
        });
        metaRow.addView(ghBtn);
        headerCard.addView(metaRow, mLp);
        contentContainer.addView(headerCard);

        addSectionHeader("Device Hardware");
        LinearLayout hwCard = makeSettingsCard();
        addKeyValueRow(hwCard, "Device", Build.MANUFACTURER + " " + Build.MODEL, COL_TEXT);
        addHairline(hwCard);
        addKeyValueRow(hwCard, "SoC / ABI",
                (Build.VERSION.SDK_INT >= 31 ? Build.SOC_MODEL : Build.HARDWARE) + " · arm64-v8a", COL_TEXT);
        addHairline(hwCard);
        addKeyValueRow(hwCard, "CPU Cores", cpuCores + " cores", COL_TEXT);
        addHairline(hwCard);
        addKeyValueRow(hwCard, "Vulkan API", vulkanVersionStr, vulkanMajor >= 1 ? COL_PLAY : COL_WARN);
        addHairline(hwCard);
        addKeyValueRow(hwCard, "Kernel Page Size", pageSizeBytes + " bytes",
                pageSizeBytes == 4096 ? COL_PLAY : COL_WARN);
        addHairline(hwCard);
        addProgressRow(hwCard, "Memory (RAM)",
                String.format(Locale.US, "%.1f / %.1f GB free", availRamGb, totalRamGb),
                totalRamGb > 0 ? (float) ((totalRamGb - availRamGb) / totalRamGb) : 0f);
        addHairline(hwCard);
        addProgressRow(hwCard, "Internal Storage",
                String.format(Locale.US, "%.1f / %.1f GB free", freeStorageGb, totalStorageGb),
                totalStorageGb > 0 ? (float) ((totalStorageGb - freeStorageGb) / totalStorageGb) : 0f);
        contentContainer.addView(hwCard);

        addSectionHeader("Build & License");
        LinearLayout licCard = makeSettingsCard();
        addKeyValueRow(licCard, "Version", "0.1.0 (Milestone 12)", COL_TEXT);
        addHairline(licCard);
        addKeyValueRow(licCard, "License", "GPL-3.0-or-later", COL_SUBTEXT);
        addHairline(licCard);
        addKeyValueRow(licCard, "Components", "FEXCore, Vulkan 1.2 (ash), Naga", COL_SUBTEXT);
        contentContainer.addView(licCard);
    }

    // -------------------------------------------------------------------------
    // Cover-art scanner & safe downscaled bitmap decoder
    // -------------------------------------------------------------------------

    private File findCoverImage(File folder) {
        if (folder == null || !folder.isDirectory()) return null;
        String[] preferred = {
                "cover", "poster", "boxart", "banner", "keyart", "hero",
                "background", "splash", "logo", "icon", "folder", "thumb"
        };
        List<File> dirsToCheck = new ArrayList<>();
        dirsToCheck.add(folder);
        for (String sub : new String[] { "Assets", "assets", "Images", "images", "Art", "art", "Media", "media" }) {
            File d = new File(folder, sub);
            if (d.isDirectory()) dirsToCheck.add(d);
        }

        File firstFallback = null;
        for (File dir : dirsToCheck) {
            File[] files = dir.listFiles();
            if (files == null) continue;
            Arrays.sort(files, Comparator.comparing(File::getName));
            for (File f : files) {
                if (!f.isFile()) continue;
                String lower = f.getName().toLowerCase(Locale.US);
                if (!isImageFile(lower)) continue;
                if (firstFallback == null) firstFallback = f;
                for (String key : preferred) {
                    if (lower.contains(key)) return f;
                }
            }
        }
        return firstFallback;
    }

    private boolean isImageFile(String lowerName) {
        return lowerName.endsWith(".png")
                || lowerName.endsWith(".jpg")
                || lowerName.endsWith(".jpeg")
                || lowerName.endsWith(".webp");
    }

    private Bitmap decodeCoverBitmap(File file, int maxDim) {
        String key = file.getAbsolutePath() + "@" + maxDim;
        if (coverCache.containsKey(key)) return coverCache.get(key);
        try {
            BitmapFactory.Options bounds = new BitmapFactory.Options();
            bounds.inJustDecodeBounds = true;
            BitmapFactory.decodeFile(file.getAbsolutePath(), bounds);
            if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return null;

            int sample = 1;
            int longest = Math.max(bounds.outWidth, bounds.outHeight);
            while (longest / sample > maxDim) sample *= 2;

            BitmapFactory.Options opts = new BitmapFactory.Options();
            opts.inSampleSize = sample;
            opts.inPreferredConfig = Bitmap.Config.RGB_565;
            Bitmap bmp = BitmapFactory.decodeFile(file.getAbsolutePath(), opts);
            if (bmp != null) coverCache.put(key, bmp);
            return bmp;
        } catch (Exception ignored) {
            return null;
        }
    }

    // -------------------------------------------------------------------------
    // Log reader & one-tap Download to Android Downloads (no USB/ADB needed)
    // -------------------------------------------------------------------------

    private String readLogTail(int maxChars) {
        if (!logFile.isFile()) {
            return "No runtime logs yet.\nTap Play or Run Self-Test on the Games tab, then return here to view or download the log.";
        }
        try (FileInputStream in = new FileInputStream(logFile)) {
            long len = logFile.length();
            if (len > maxChars) {
                //noinspection ResultOfMethodCallIgnored
                in.skip(len - maxChars);
            }
            byte[] buf = new byte[(int) Math.min(len, maxChars)];
            int n = in.read(buf);
            if (n <= 0) return "(empty log)";
            return new String(buf, 0, n, StandardCharsets.UTF_8);
        } catch (Exception e) {
            return "Failed reading log: " + e.getMessage();
        }
    }

    private String readLastSystemCrash() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return "";
        try {
            ActivityManager am = (ActivityManager) getSystemService(ACTIVITY_SERVICE);
            if (am == null) return "";
            List<android.app.ApplicationExitInfo> exits = am.getHistoricalProcessExitReasons(getPackageName(), 0, 3);
            if (exits == null || exits.isEmpty()) return "";
            StringBuilder sb = new StringBuilder();
            sb.append("\n=== Android System Exit Reasons (Tombstone) ===\n");
            for (android.app.ApplicationExitInfo info : exits) {
                sb.append("reason=").append(info.getReason())
                  .append(" status/sig=").append(info.getStatus())
                  .append(" desc=").append(info.getDescription()).append("\n");
                if (info.getReason() != 5) continue;
                try (InputStream trace = info.getTraceInputStream()) {
                    if (trace != null) {
                        java.io.ByteArrayOutputStream baos = new java.io.ByteArrayOutputStream();
                        byte[] buf = new byte[16384];
                        int n;
                        while ((n = trace.read(buf)) > 0 && baos.size() < 512 * 1024) baos.write(buf, 0, n);
                        byte[] raw = baos.toByteArray();
                        StringBuilder run = new StringBuilder();
                        List<String> strs = new ArrayList<>();
                        for (byte b : raw) {
                            int c = b & 0xFF;
                            if (c >= 32 && c <= 126) {
                                run.append((char) c);
                            } else {
                                if (run.length() >= 5) strs.add(run.toString());
                                run.setLength(0);
                            }
                        }
                        if (run.length() >= 5) strs.add(run.toString());
                        int printed = 0;
                        for (int idx = 0; idx < strs.size() && printed < 120; idx++) {
                            String s = strs.get(idx);
                            if (s.contains("victory_android") || s.contains("FEXCore") || s.contains("vixemu")
                                    || s.contains("linker64") || s.contains("SIGSEGV") || s.contains("null pointer")
                                    || s.contains("dlopen") || s.contains("call_constructors")) {
                                int from = Math.max(0, idx - 2);
                                int to = Math.min(strs.size(), idx + 4);
                                for (int k = from; k < to; k++) {
                                    sb.append("  ").append(strs.get(k)).append("\n");
                                    printed++;
                                }
                                sb.append("---\n");
                            }
                        }
                    }
                } catch (Exception ignored) { }
            }
            return sb.toString();
        } catch (Exception e) {
            return "\n[exit-info error: " + e.getMessage() + "]\n";
        }
    }

    private String buildFullExportLog() {
        StringBuilder sb = new StringBuilder();
        sb.append("VIXemu Runtime Log Export\n");
        sb.append("Device: ").append(Build.MANUFACTURER).append(" ").append(Build.MODEL).append("\n");
        sb.append("Android API: ").append(Build.VERSION.SDK_INT).append(" | PageSize: ").append(pageSizeBytes).append("\n");
        sb.append("Vulkan: ").append(vulkanVersionStr).append(" | Driver: ").append(selectedDriver).append("\n");
        sb.append("Selected GameDir: ").append(selectedGameDir).append("\n");
        sb.append("Selected Exe: ").append(selectedExePath).append("\n");
        sb.append("------------------------------------------------------------\n");
        sb.append(readLogTail(256 * 1024));
        sb.append(readLastSystemCrash());
        return sb.toString();
    }

    private void exportLogToDownloads() {
        String stamp = new SimpleDateFormat("yyyyMMdd_HHmmss", Locale.US).format(new Date());
        String filename = "VIXemu_log_" + stamp + ".txt";
        byte[] payload = buildFullExportLog().getBytes(StandardCharsets.UTF_8);

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            try {
                ContentValues values = new ContentValues();
                values.put(MediaStore.Downloads.DISPLAY_NAME, filename);
                values.put(MediaStore.Downloads.MIME_TYPE, "text/plain");
                values.put(MediaStore.Downloads.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS);
                Uri uri = getContentResolver().insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values);
                if (uri != null) {
                    try (OutputStream out = getContentResolver().openOutputStream(uri)) {
                        if (out != null) {
                            out.write(payload);
                            out.flush();
                            Toast.makeText(this, "Saved to Downloads/" + filename, Toast.LENGTH_LONG).show();
                            return;
                        }
                    }
                }
            } catch (Exception ignored) {
                // Fall through to SAF picker
            }
        }

        Intent intent = new Intent(Intent.ACTION_CREATE_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        intent.setType("text/plain");
        intent.putExtra(Intent.EXTRA_TITLE, filename);
        try {
            startActivityForResult(intent, REQ_EXPORT_LOG_DOC);
        } catch (Exception e) {
            Toast.makeText(this, "Export failed: " + e.getMessage(), Toast.LENGTH_LONG).show();
        }
    }

    // -------------------------------------------------------------------------
    // Library scanner, config persistence, and native launch
    // -------------------------------------------------------------------------

    private List<GameEntry> scanGameLibrary() {
        List<GameEntry> out = new ArrayList<>();
        Set<String> seen = new LinkedHashSet<>();

        for (String path : registeredFolders) {
            File dir = new File(path);
            if (dir.isDirectory() && seen.add(dir.getAbsolutePath())) {
                out.add(inspectGameFolder(dir));
            }
        }

        File defaultRoot = new File(Environment.getExternalStorageDirectory(), "VIXemu/Games");
        if (defaultRoot.isDirectory()) {
            File[] subs = defaultRoot.listFiles();
            if (subs != null) {
                Arrays.sort(subs, Comparator.comparing(File::getName));
                for (File sub : subs) {
                    if (sub.isDirectory() && seen.add(sub.getAbsolutePath())) {
                        out.add(inspectGameFolder(sub));
                    }
                }
            }
        }
        return out;
    }

    private GameEntry inspectGameFolder(File dir) {
        GameEntry g = new GameEntry();
        g.folder = dir;
        g.title = dir.getName();
        g.coverImage = findCoverImage(dir);

        File[] files = dir.listFiles();
        if (files != null) {
            Arrays.sort(files, Comparator.comparing(File::getName));
            g.assetCount = files.length;
            for (File f : files) {
                if (f.isFile() && f.getName().toLowerCase(Locale.US).endsWith(".exe")) {
                    g.exe = f;
                    g.exeBytes = f.length();
                    g.peValid = checkPeMagic(f);
                    break;
                }
            }
        }
        return g;
    }

    private boolean checkPeMagic(File f) {
        try (FileInputStream in = new FileInputStream(f)) {
            byte[] hdr = new byte[2];
            return in.read(hdr) == 2 && hdr[0] == 'M' && hdr[1] == 'Z';
        } catch (Exception ignored) {
            return false;
        }
    }

    private GameEntry resolveSelectedGame(List<GameEntry> games) {
        for (GameEntry g : games) {
            if (g.folder.getAbsolutePath().equals(selectedGameDir)) return g;
        }
        if (!games.isEmpty()) {
            GameEntry first = games.get(0);
            selectedGameDir = first.folder.getAbsolutePath();
            selectedExePath = first.exe != null ? first.exe.getAbsolutePath() : "";
            return first;
        }
        return null;
    }

    private void pickGameFolder() {
        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE);
        try {
            startActivityForResult(intent, REQ_PICK_GAME_FOLDER);
        } catch (Exception e) {
            Toast.makeText(this, "Folder picker unavailable", Toast.LENGTH_SHORT).show();
        }
    }

    private void pickDriverFile() {
        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        intent.setType("*/*");
        try {
            startActivityForResult(intent, REQ_PICK_DRIVER);
        } catch (Exception e) {
            Toast.makeText(this, "File picker unavailable", Toast.LENGTH_SHORT).show();
        }
    }

    private void requestAllFilesPermission() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            try {
                Intent i = new Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION,
                        Uri.parse("package:" + getPackageName()));
                startActivity(i);
            } catch (Exception e) {
                startActivity(new Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION));
            }
        }
    }

    @Override
    protected void onActivityResult(int req, int res, Intent data) {
        super.onActivityResult(req, res, data);
        if (res != RESULT_OK || data == null || data.getData() == null) return;
        Uri uri = data.getData();

        if (req == REQ_PICK_GAME_FOLDER) {
            String realPath = resolveTreeUriToPath(uri);
            if (realPath != null) {
                registeredFolders.add(realPath);
                selectedGameDir = realPath;
                GameEntry g = inspectGameFolder(new File(realPath));
                selectedExePath = g.exe != null ? g.exe.getAbsolutePath() : "";
                saveConfig();
                Toast.makeText(this, "Added folder: " + g.title, Toast.LENGTH_SHORT).show();
                renderCurrentTab();
            } else {
                Toast.makeText(this, "Could not resolve folder path", Toast.LENGTH_LONG).show();
            }
        } else if (req == REQ_PICK_DRIVER) {
            String name = queryFileName(uri);
            if (name == null || name.isEmpty()) name = "custom_driver.zip";
            File dst = new File(driversDir, name);
            try (InputStream in = getContentResolver().openInputStream(uri);
                 OutputStream out = new FileOutputStream(dst)) {
                if (in != null) {
                    byte[] buf = new byte[16384];
                    int n;
                    while ((n = in.read(buf)) > 0) out.write(buf, 0, n);
                    String extractedSo = extractTurnipSo(dst);
                    selectedDriver = name;
                    selectedDriverSo = extractedSo != null ? extractedSo : "";
                    saveConfig();
                    Toast.makeText(this,
                            extractedSo != null ? "Turnip driver ready: " + name : "Driver imported: " + name,
                            Toast.LENGTH_SHORT).show();
                    renderCurrentTab();
                }
            } catch (Exception e) {
                Toast.makeText(this, "Import failed: " + e.getMessage(), Toast.LENGTH_LONG).show();
            }
        } else if (req == REQ_EXPORT_LOG_DOC) {
            try (OutputStream out = getContentResolver().openOutputStream(uri)) {
                if (out != null) {
                    out.write(buildFullExportLog().getBytes(StandardCharsets.UTF_8));
                    Toast.makeText(this, "Log exported", Toast.LENGTH_SHORT).show();
                }
            } catch (Exception e) {
                Toast.makeText(this, "Export failed: " + e.getMessage(), Toast.LENGTH_LONG).show();
            }
        }
    }

    private String resolveTreeUriToPath(Uri treeUri) {
        try {
            String docId = DocumentsContract.getTreeDocumentId(treeUri);
            String[] parts = docId.split(":", 2);
            if (parts.length == 2 && "primary".equalsIgnoreCase(parts[0])) {
                return Environment.getExternalStorageDirectory().getAbsolutePath() + "/" + parts[1];
            }
            if (parts.length == 1 && "primary".equalsIgnoreCase(parts[0])) {
                return Environment.getExternalStorageDirectory().getAbsolutePath();
            }
        } catch (Exception ignored) {
        }
        return null;
    }

    private String queryFileName(Uri uri) {
        try (Cursor c = getContentResolver().query(uri, null, null, null, null)) {
            if (c != null && c.moveToFirst()) {
                int idx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME);
                if (idx >= 0) return c.getString(idx);
            }
        } catch (Exception ignored) {
        }
        return null;
    }

    private String extractTurnipSo(File archive) {
        String lower = archive.getName().toLowerCase(Locale.US);
        if (lower.endsWith(".so")) {
            return archive.getAbsolutePath();
        }
        if (!lower.endsWith(".zip")) {
            return null;
        }
        File outDir = new File(driversDir, archive.getName() + "_unpacked");
        //noinspection ResultOfMethodCallIgnored
        outDir.mkdirs();
        String foundSo = null;
        try (ZipInputStream zin = new ZipInputStream(new FileInputStream(archive))) {
            ZipEntry entry;
            byte[] buf = new byte[16384];
            while ((entry = zin.getNextEntry()) != null) {
                if (entry.isDirectory()) continue;
                String baseName = new File(entry.getName()).getName();
                if (!baseName.toLowerCase(Locale.US).endsWith(".so")) continue;
                File outFile = new File(outDir, baseName);
                try (FileOutputStream fos = new FileOutputStream(outFile)) {
                    int n;
                    while ((n = zin.read(buf)) > 0) fos.write(buf, 0, n);
                }
                if (foundSo == null || baseName.toLowerCase(Locale.US).contains("vulkan")) {
                    foundSo = outFile.getAbsolutePath();
                }
            }
        } catch (Exception ignored) {
        }
        return foundSo;
    }

    private String findDriverSoFor(String driverName) {
        File direct = new File(driversDir, driverName);
        if (direct.isFile() && driverName.toLowerCase(Locale.US).endsWith(".so")) {
            return direct.getAbsolutePath();
        }
        File unpacked = new File(driversDir, driverName + "_unpacked");
        if (unpacked.isDirectory()) {
            File[] files = unpacked.listFiles();
            if (files != null) {
                for (File f : files) {
                    if (f.isFile() && f.getName().toLowerCase(Locale.US).endsWith(".so")) {
                        return f.getAbsolutePath();
                    }
                }
            }
        }
        return direct.isFile() ? extractTurnipSo(direct) : "";
    }

    private List<String> listAvailableDrivers() {
        List<String> list = new ArrayList<>();
        list.add(SYSTEM_DRIVER);
        File[] files = driversDir.listFiles();
        if (files != null) {
            Arrays.sort(files, Comparator.comparing(File::getName));
            for (File f : files) {
                if (f.isFile()) list.add(f.getName());
            }
        }
        return list;
    }

    private void appendLauncherLog(String msg) {
        try {
            //noinspection ResultOfMethodCallIgnored
            victoryDir.mkdirs();
            String line = "[" + (System.currentTimeMillis() / 1000L) + "] [LAUNCHER] " + msg + "\n";
            try (FileOutputStream out = new FileOutputStream(logFile, true)) {
                out.write(line.getBytes(StandardCharsets.UTF_8));
            }
        } catch (Exception ignored) {
        }
    }

    private void launchRuntime() {
        saveConfig();
        appendLauncherLog("Tap Play -> preflight System.loadLibrary(victory_android)");
        try {
            System.loadLibrary("victory_android");
            appendLauncherLog("libvictory_android.so loaded cleanly -> starting NativeActivity");
            startActivity(new Intent(this, NativeActivity.class));
        } catch (Throwable t) {
            appendLauncherLog("FATAL dlopen/loadLibrary failed: " + t.getClass().getSimpleName() + ": " + t.getMessage());
            Toast.makeText(this, "Native load failed — see Runtime Logs", Toast.LENGTH_LONG).show();
            currentTab = Tab.SETTINGS;
            renderCurrentTab();
        }
    }

    private void loadSavedConfig() {
        if (!configFile.isFile()) return;
        try (FileInputStream in = new FileInputStream(configFile)) {
            byte[] buf = new byte[(int) Math.min(configFile.length(), 65536)];
            int n = in.read(buf);
            if (n <= 0) return;
            String text = new String(buf, 0, n, StandardCharsets.UTF_8);
            for (String line : text.split("\n")) {
                int eq = line.indexOf('=');
                if (eq <= 0) continue;
                String k = line.substring(0, eq).trim();
                String v = line.substring(eq + 1).trim();
                switch (k) {
                    case "game_dir": selectedGameDir = v; break;
                    case "exe": selectedExePath = v; break;
                    case "driver": if (!v.isEmpty()) selectedDriver = v; break;
                    case "driver_so": selectedDriverSo = v; break;
                    case "multiblock": fexMultiblock = !"false".equalsIgnoreCase(v); break;
                    case "folder": if (!v.isEmpty()) registeredFolders.add(v); break;
                    default: break;
                }
            }
        } catch (Exception ignored) {
        }
    }

    private void saveConfig() {
        StringBuilder sb = new StringBuilder();
        sb.append("game_dir=").append(selectedGameDir).append('\n');
        sb.append("exe=").append(selectedExePath).append('\n');
        sb.append("driver=").append(selectedDriver).append('\n');
        sb.append("driver_so=").append(selectedDriverSo).append('\n');
        sb.append("multiblock=").append(fexMultiblock).append('\n');
        for (String f : registeredFolders) {
            sb.append("folder=").append(f).append('\n');
        }
        try (FileOutputStream out = new FileOutputStream(configFile)) {
            out.write(sb.toString().getBytes(StandardCharsets.UTF_8));
        } catch (Exception ignored) {
        }
    }

    private void probeHardwareSpecs() {
        pageSizeBytes = Os.sysconf(OsConstants._SC_PAGESIZE);
        cpuCores = Runtime.getRuntime().availableProcessors();

        ActivityManager am = (ActivityManager) getSystemService(ACTIVITY_SERVICE);
        if (am != null) {
            ActivityManager.MemoryInfo mi = new ActivityManager.MemoryInfo();
            am.getMemoryInfo(mi);
            totalRamGb = mi.totalMem / (1024.0 * 1024.0 * 1024.0);
            availRamGb = mi.availMem / (1024.0 * 1024.0 * 1024.0);
        }

        StatFs stat = new StatFs(Environment.getDataDirectory().getPath());
        totalStorageGb = (stat.getBlockCountLong() * (double) stat.getBlockSizeLong()) / (1024.0 * 1024.0 * 1024.0);
        freeStorageGb = (stat.getAvailableBlocksLong() * (double) stat.getBlockSizeLong()) / (1024.0 * 1024.0 * 1024.0);

        vulkanVersionStr = "Unavailable";
        vulkanMajor = 0;
        PackageManager pm = getPackageManager();
        for (FeatureInfo fi : pm.getSystemAvailableFeatures()) {
            if (PackageManager.FEATURE_VULKAN_HARDWARE_VERSION.equals(fi.name)) {
                int v = fi.version;
                vulkanMajor = (v >> 22) & 0x3FF;
                int minor = (v >> 12) & 0x3FF;
                int patch = v & 0xFFF;
                vulkanVersionStr = String.format(Locale.US, "Vulkan %d.%d.%d", vulkanMajor, minor, patch);
                break;
            }
        }
    }

    // -------------------------------------------------------------------------
    // UI helpers
    // -------------------------------------------------------------------------

    private void addSectionHeader(String title) {
        TextView tv = new TextView(this);
        tv.setText(title.toUpperCase(Locale.US));
        tv.setTextColor(COL_MUTED);
        tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11);
        tv.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        lp.topMargin = dp(18);
        lp.bottomMargin = dp(8);
        contentContainer.addView(tv, lp);
    }

    private LinearLayout makeSettingsCard() {
        LinearLayout card = new LinearLayout(this);
        card.setOrientation(LinearLayout.VERTICAL);
        card.setBackground(roundedRect(COL_SURFACE, COL_BORDER, dp(12)));
        clipRounded(card, dp(12));
        return card;
    }

    private void addHairline(LinearLayout parent) {
        View v = new View(this);
        v.setBackgroundColor(COL_BORDER);
        parent.addView(v, new LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, dp(1)));
    }

    private void addKeyValueRow(LinearLayout parent, String key, String value, int valueColor) {
        LinearLayout row = new LinearLayout(this);
        row.setOrientation(LinearLayout.HORIZONTAL);
        row.setGravity(Gravity.CENTER_VERTICAL);
        row.setPadding(dp(14), dp(12), dp(14), dp(12));

        TextView kTv = new TextView(this);
        kTv.setText(key);
        kTv.setTextColor(COL_SUBTEXT);
        kTv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13);
        row.addView(kTv, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));

        TextView vTv = new TextView(this);
        vTv.setText(value);
        vTv.setTextColor(valueColor);
        vTv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13);
        vTv.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        row.addView(vTv);
        parent.addView(row);
    }

    private void addProgressRow(LinearLayout parent, String label, String readout, float usedRatio) {
        LinearLayout box = new LinearLayout(this);
        box.setOrientation(LinearLayout.VERTICAL);
        box.setPadding(dp(14), dp(12), dp(14), dp(12));

        LinearLayout top = new LinearLayout(this);
        top.setOrientation(LinearLayout.HORIZONTAL);
        TextView lTv = new TextView(this);
        lTv.setText(label);
        lTv.setTextColor(COL_SUBTEXT);
        lTv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13);
        top.addView(lTv, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));

        TextView rTv = new TextView(this);
        rTv.setText(readout);
        rTv.setTextColor(COL_TEXT);
        rTv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        top.addView(rTv);
        box.addView(top);

        FrameLayout track = new FrameLayout(this);
        track.setBackground(roundedRect(COL_BG, 0, dp(3)));
        LinearLayout.LayoutParams trLp = new LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, dp(5));
        trLp.topMargin = dp(8);

        float clamped = Math.max(0.02f, Math.min(1f, usedRatio));
        View fill = new View(this);
        fill.setBackground(roundedRect(COL_ACCENT, 0, dp(3)));
        LinearLayout barWrap = new LinearLayout(this);
        barWrap.setOrientation(LinearLayout.HORIZONTAL);
        barWrap.addView(fill, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.MATCH_PARENT, clamped));
        barWrap.addView(new View(this), new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.MATCH_PARENT, 1f - clamped));
        track.addView(barWrap, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));

        box.addView(track, trLp);
        parent.addView(box);
    }

    private TextView makeActionButton(String text, int bgColor, int textColor) {
        TextView btn = new TextView(this);
        btn.setText(text);
        btn.setTextColor(textColor);
        btn.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13);
        btn.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        btn.setBackground(roundedRect(bgColor, 0, dp(8)));
        btn.setPadding(dp(16), dp(9), dp(16), dp(9));
        btn.setGravity(Gravity.CENTER);
        return btn;
    }

    private GradientDrawable roundedRect(int fill, int stroke, int radiusPx) {
        GradientDrawable d = new GradientDrawable();
        d.setColor(fill);
        d.setCornerRadius(radiusPx);
        if (stroke != 0) d.setStroke(dp(1), stroke);
        return d;
    }

    private void clipRounded(View view, final int radiusPx) {
        view.setOutlineProvider(new ViewOutlineProvider() {
            @Override
            public void getOutline(View v, Outline outline) {
                outline.setRoundRect(0, 0, v.getWidth(), v.getHeight(), radiusPx);
            }
        });
        view.setClipToOutline(true);
    }

    private String makeInitials(String name) {
        if (name == null || name.isEmpty()) return "VX";
        String[] parts = name.trim().split("[\\s_\\-]+");
        if (parts.length >= 2) {
            return ("" + parts[0].charAt(0) + parts[1].charAt(0)).toUpperCase(Locale.US);
        }
        return name.substring(0, Math.min(2, name.length())).toUpperCase(Locale.US);
    }

    private int dp(int v) {
        return Math.round(v * getResources().getDisplayMetrics().density);
    }
}
