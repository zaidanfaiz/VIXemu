package com.victory.android;

import android.app.Activity;
import android.app.ActivityManager;
import android.app.ApplicationExitInfo;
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
import android.view.Window;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.widget.FrameLayout;
import android.widget.HorizontalScrollView;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.Switch;
import android.widget.TextView;
import android.widget.Toast;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.text.SimpleDateFormat;
import java.util.ArrayList;
import java.util.Date;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Locale;
import java.util.Set;
import java.util.zip.ZipEntry;
import java.util.zip.ZipInputStream;

public class LauncherActivity extends Activity {

    private static final int REQ_PICK_GAME_DIR = 1001;
    private static final int REQ_PICK_DRIVER = 1002;
    private static final int REQ_MANAGE_STORAGE = 1003;

    private static final int COL_BG = Color.parseColor("#090B10");
    private static final int COL_SURFACE = Color.parseColor("#121620");
    private static final int COL_SURFACE_HI = Color.parseColor("#1A202E");
    private static final int COL_GLASS = Color.parseColor("#24FFFFFF");
    private static final int COL_BORDER = Color.parseColor("#1FFFFFFF");
    private static final int COL_WHITE = Color.parseColor("#F5F7FA");
    private static final int COL_MUTED = Color.parseColor("#8B96A8");
    private static final int COL_GREEN = Color.parseColor("#34D399");
    private static final int COL_AMBER = Color.parseColor("#FBBF24");
    private static final int COL_RED = Color.parseColor("#F87171");

    private static final class GameEntry {
        File folder;
        File exe;
        String title;
        Bitmap cover;
    }

    private final List<GameEntry> games = new ArrayList<>();
    private int selectedIndex = 0;
    private int currentTab = 0; // 0 = Games, 1 = Settings, 2 = About

    private String activeDriverName = "System Adreno Vulkan";
    private String activeDriverPath = "";
    private boolean multiblockEnabled = true;
    private boolean gamepadEnabled = true;
    private boolean hudEnabled = true;
    private int gamepadOpacity = 60; // 35, 60, 85
    private int gamepadScale = 100;  // 85, 100, 115

    private ImageView backdropImage;
    private LinearLayout contentHost;
    private TextView tabGames;
    private TextView tabSettings;
    private TextView tabAbout;
    private View indGames;
    private View indSettings;
    private View indAbout;
    private TextView logPreviewView;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        requestWindowFeature(Window.FEATURE_NO_TITLE);
        installJavaCrashLogger();
        loadPersistedState();
        buildRootUi();
        refreshCurrentTab();
        hideSystemBars();
    }

    @Override
    protected void onResume() {
        super.onResume();
        hideSystemBars();
        if (currentTab == 1 && logPreviewView != null) {
            logPreviewView.setText(readTailLog(8192));
        }
    }

    private void hideSystemBars() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            WindowInsetsController c = getWindow().getInsetsController();
            if (c != null) {
                c.hide(WindowInsets.Type.statusBars() | WindowInsets.Type.navigationBars());
                c.setSystemBarsBehavior(WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
            }
        }
    }

    private void installJavaCrashLogger() {
        final Thread.UncaughtExceptionHandler prev = Thread.getDefaultUncaughtExceptionHandler();
        Thread.setDefaultUncaughtExceptionHandler((t, e) -> {
            appendLog("[JAVA CRASH] thread=" + t.getName() + " " + e.toString());
            for (StackTraceElement el : e.getStackTrace()) {
                appendLog("  at " + el.toString());
            }
            if (prev != null) prev.uncaughtException(t, e);
        });
    }

    private void buildRootUi() {
        FrameLayout root = new FrameLayout(this);
        root.setBackgroundColor(COL_BG);

        // Full-bleed dynamic game artwork backdrop
        backdropImage = new ImageView(this);
        backdropImage.setScaleType(ImageView.ScaleType.CENTER_CROP);
        backdropImage.setAlpha(0.38f);
        root.addView(backdropImage, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));

        // Left-to-right obsidian gradient scrim
        View scrimH = new View(this);
        GradientDrawable gdH = new GradientDrawable(
                GradientDrawable.Orientation.LEFT_RIGHT,
                new int[]{Color.parseColor("#F2090B10"), Color.parseColor("#B8090B10"), Color.parseColor("#55090B10")});
        scrimH.setBackground(gdH);
        root.addView(scrimH, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));

        // Bottom-to-top obsidian gradient scrim
        View scrimV = new View(this);
        GradientDrawable gdV = new GradientDrawable(
                GradientDrawable.Orientation.BOTTOM_TOP,
                new int[]{Color.parseColor("#FA090B10"), Color.parseColor("#70090B10"), Color.parseColor("#CC090B10")});
        scrimV.setBackground(gdV);
        root.addView(scrimV, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));

        // Non-overlapping vertical shell: slim top bar + body host
        LinearLayout shell = new LinearLayout(this);
        shell.setOrientation(LinearLayout.VERTICAL);

        shell.addView(buildTopBar(), new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, dp(56)));

        contentHost = new LinearLayout(this);
        contentHost.setOrientation(LinearLayout.VERTICAL);
        LinearLayout.LayoutParams bodyLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, 0, 1f);
        shell.addView(contentHost, bodyLp);

        root.addView(shell, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));

        setContentView(root);
    }

    private View buildTopBar() {
        LinearLayout bar = new LinearLayout(this);
        bar.setOrientation(LinearLayout.HORIZONTAL);
        bar.setGravity(Gravity.CENTER_VERTICAL);
        bar.setPadding(dp(28), dp(10), dp(28), dp(2));

        // Brand wordmark
        TextView brand = new TextView(this);
        brand.setText("VIXEMU");
        brand.setTextColor(COL_WHITE);
        brand.setTextSize(TypedValue.COMPLEX_UNIT_SP, 15);
        brand.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        brand.setLetterSpacing(0.14f);
        bar.addView(brand);

        TextView vkTag = new TextView(this);
        vkTag.setText(getVulkanVersionShort());
        vkTag.setTextColor(COL_GREEN);
        vkTag.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10);
        vkTag.setTypeface(Typeface.MONOSPACE, Typeface.BOLD);
        LinearLayout.LayoutParams vkLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        vkLp.leftMargin = dp(10);
        bar.addView(vkTag, vkLp);

        // Tabs
        LinearLayout tabs = new LinearLayout(this);
        tabs.setOrientation(LinearLayout.HORIZONTAL);
        tabs.setGravity(Gravity.CENTER_VERTICAL);
        LinearLayout.LayoutParams tabsLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.MATCH_PARENT);
        tabsLp.leftMargin = dp(28);

        LinearLayout t0 = makeTab("Games", 0);
        tabGames = (TextView) t0.getChildAt(0);
        indGames = t0.getChildAt(1);
        tabs.addView(t0);

        LinearLayout t1 = makeTab("Settings", 1);
        tabSettings = (TextView) t1.getChildAt(0);
        indSettings = t1.getChildAt(1);
        tabs.addView(t1);

        LinearLayout t2 = makeTab("About", 2);
        tabAbout = (TextView) t2.getChildAt(0);
        indAbout = t2.getChildAt(1);
        tabs.addView(t2);

        bar.addView(tabs, tabsLp);

        View spacer = new View(this);
        bar.addView(spacer, new LinearLayout.LayoutParams(0, 1, 1f));

        // Quick Add Game action
        TextView addBtn = makeButton("+ Add Game", COL_GLASS, COL_WHITE, COL_BORDER, 12, 14, 7);
        addBtn.setOnClickListener(v -> openGameFolderPicker());
        bar.addView(addBtn);

        return bar;
    }

    private LinearLayout makeTab(String label, final int index) {
        LinearLayout wrap = new LinearLayout(this);
        wrap.setOrientation(LinearLayout.VERTICAL);
        wrap.setGravity(Gravity.CENTER_HORIZONTAL | Gravity.BOTTOM);
        wrap.setPadding(dp(14), dp(4), dp(14), dp(4));
        wrap.setLayoutParams(new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.MATCH_PARENT));

        TextView tv = new TextView(this);
        tv.setText(label);
        tv.setSingleLine(true);
        tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13.5f);
        tv.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        wrap.addView(tv, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT));

        View ind = new View(this);
        LinearLayout.LayoutParams ilp = new LinearLayout.LayoutParams(dp(28), dp(2));
        ilp.topMargin = dp(6);
        wrap.addView(ind, ilp);

        wrap.setOnClickListener(v -> {
            currentTab = index;
            refreshCurrentTab();
        });
        return wrap;
    }

    private void updateTabStyles() {
        TextView[] tvs = {tabGames, tabSettings, tabAbout};
        View[] inds = {indGames, indSettings, indAbout};
        for (int i = 0; i < 3; i++) {
            boolean active = (i == currentTab);
            tvs[i].setTextColor(active ? COL_WHITE : COL_MUTED);
            inds[i].setBackgroundColor(active ? COL_WHITE : Color.TRANSPARENT);
        }
    }

    private void refreshCurrentTab() {
        updateTabStyles();
        updateBackdrop();
        contentHost.removeAllViews();
        logPreviewView = null;
        if (currentTab == 0) {
            buildGamesTab(contentHost);
        } else if (currentTab == 1) {
            buildSettingsTab(contentHost);
        } else {
            buildAboutTab(contentHost);
        }
    }

    private void updateBackdrop() {
        if (!games.isEmpty() && selectedIndex < games.size() && games.get(selectedIndex).cover != null) {
            backdropImage.setImageBitmap(games.get(selectedIndex).cover);
            backdropImage.setVisibility(View.VISIBLE);
        } else {
            backdropImage.setImageDrawable(null);
            backdropImage.setVisibility(View.GONE);
        }
    }

    // -------------------------------------------------------------------------
    // GAMES TAB — Fits 100% inside a single landscape viewport, zero overlap!
    // -------------------------------------------------------------------------
    private void buildGamesTab(LinearLayout host) {
        host.setPadding(dp(24), dp(6), dp(24), dp(12));

        // Slim storage permission notice only when needed
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && !Environment.isExternalStorageManager()) {
            LinearLayout perm = new LinearLayout(this);
            perm.setOrientation(LinearLayout.HORIZONTAL);
            perm.setGravity(Gravity.CENTER_VERTICAL);
            perm.setBackground(roundedRect(Color.parseColor("#2A2210"), Color.parseColor("#66FBBF24"), dp(10)));
            perm.setPadding(dp(14), dp(6), dp(10), dp(6));

            TextView msg = new TextView(this);
            msg.setText("Storage permission required for zero-copy game folder access");
            msg.setTextColor(COL_AMBER);
            msg.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
            perm.addView(msg, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));

            TextView allow = makeButton("Allow", COL_AMBER, COL_BG, 0, 11, 14, 5);
            allow.setOnClickListener(v -> requestAllFilesAccess());
            perm.addView(allow);

            LinearLayout.LayoutParams plp = new LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
            plp.bottomMargin = dp(8);
            host.addView(perm, plp);
        }

        if (games.isEmpty()) {
            // Clean centered empty state (no boxy card)
            LinearLayout empty = new LinearLayout(this);
            empty.setOrientation(LinearLayout.VERTICAL);
            empty.setGravity(Gravity.CENTER);

            TextView title = new TextView(this);
            title.setText("No Games in Library");
            title.setTextColor(COL_WHITE);
            title.setTextSize(TypedValue.COMPLEX_UNIT_SP, 24);
            title.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
            title.setGravity(Gravity.CENTER);
            empty.addView(title, new LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT));

            TextView sub = new TextView(this);
            sub.setText("Add a folder containing an Xbox GDK x86-64 executable, or run the built-in FEXCore self-test.");
            sub.setTextColor(COL_MUTED);
            sub.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13);
            sub.setGravity(Gravity.CENTER);
            LinearLayout.LayoutParams slp = new LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
            slp.topMargin = dp(6);
            slp.bottomMargin = dp(20);
            empty.addView(sub, slp);

            LinearLayout row = new LinearLayout(this);
            row.setOrientation(LinearLayout.HORIZONTAL);
            row.setGravity(Gravity.CENTER);

            TextView add = makeButton("+ Add Game Folder", COL_WHITE, COL_BG, 0, 13, 22, 10);
            add.setOnClickListener(v -> openGameFolderPicker());
            row.addView(add);

            TextView st = makeButton("Run Self-Test", COL_GLASS, COL_WHITE, COL_BORDER, 13, 18, 10);
            LinearLayout.LayoutParams stLp = new LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
            stLp.leftMargin = dp(10);
            st.setOnClickListener(v -> launchRuntime(null));
            row.addView(st, stLp);

            empty.addView(row);
            host.addView(empty, new LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT, 0, 1f));
            return;
        }

        if (selectedIndex >= games.size()) selectedIndex = 0;
        GameEntry active = games.get(selectedIndex);

        // Borderless Hero Area (upper half)
        LinearLayout hero = new LinearLayout(this);
        hero.setOrientation(LinearLayout.HORIZONTAL);
        hero.setGravity(Gravity.CENTER_VERTICAL);
        hero.setPadding(dp(4), dp(4), dp(4), dp(8));

        FrameLayout coverWrap = new FrameLayout(this);
        coverWrap.setBackground(roundedRect(COL_SURFACE, COL_BORDER, dp(12)));
        clipRounded(coverWrap, dp(12));
        if (active.cover != null) {
            ImageView iv = new ImageView(this);
            iv.setScaleType(ImageView.ScaleType.CENTER_CROP);
            iv.setImageBitmap(active.cover);
            coverWrap.addView(iv, new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));
        } else {
            TextView init = new TextView(this);
            init.setText(makeInitials(active.title));
            init.setTextColor(COL_MUTED);
            init.setTextSize(TypedValue.COMPLEX_UNIT_SP, 28);
            init.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
            init.setGravity(Gravity.CENTER);
            coverWrap.addView(init, new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));
        }
        LinearLayout.LayoutParams covLp = new LinearLayout.LayoutParams(dp(96), dp(128));
        covLp.rightMargin = dp(20);
        hero.addView(coverWrap, covLp);

        LinearLayout info = new LinearLayout(this);
        info.setOrientation(LinearLayout.VERTICAL);

        TextView title = new TextView(this);
        title.setText(cleanTitle(active.title));
        title.setTextColor(COL_WHITE);
        title.setTextSize(TypedValue.COMPLEX_UNIT_SP, 26);
        title.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        title.setMaxLines(1);
        title.setEllipsize(TextUtils.TruncateAt.END);
        info.addView(title);

        TextView meta = new TextView(this);
        String exeName = active.exe != null ? active.exe.getName() : "No .exe detected";
        meta.setText(exeName + "   \u00B7   " + activeDriverName);
        meta.setTextColor(COL_MUTED);
        meta.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        meta.setMaxLines(1);
        meta.setEllipsize(TextUtils.TruncateAt.END);
        LinearLayout.LayoutParams metaLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        metaLp.topMargin = dp(4);
        metaLp.bottomMargin = dp(14);
        info.addView(meta, metaLp);

        LinearLayout actions = new LinearLayout(this);
        actions.setOrientation(LinearLayout.HORIZONTAL);
        actions.setGravity(Gravity.CENTER_VERTICAL);

        TextView playBtn = makeButton("\u25B6   Play", COL_WHITE, COL_BG, 0, 13, 28, 10);
        playBtn.setOnClickListener(v -> launchRuntime(active));
        actions.addView(playBtn);

        TextView testBtn = makeButton("Self-Test", COL_GLASS, COL_WHITE, COL_BORDER, 12, 16, 10);
        LinearLayout.LayoutParams tLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        tLp.leftMargin = dp(10);
        testBtn.setOnClickListener(v -> launchRuntime(null));
        actions.addView(testBtn, tLp);

        TextView logsBtn = makeButton("Logs", COL_GLASS, COL_WHITE, COL_BORDER, 12, 16, 10);
        LinearLayout.LayoutParams lLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        lLp.leftMargin = dp(8);
        logsBtn.setOnClickListener(v -> {
            currentTab = 1;
            refreshCurrentTab();
        });
        actions.addView(logsBtn, lLp);

        TextView rmBtn = makeButton("Remove", Color.TRANSPARENT, COL_MUTED, COL_BORDER, 12, 14, 10);
        LinearLayout.LayoutParams rLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        rLp.leftMargin = dp(8);
        rmBtn.setOnClickListener(v -> removeSelectedGame());
        actions.addView(rmBtn, rLp);

        info.addView(actions);
        hero.addView(info, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));

        host.addView(hero, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, 0, 1f));

        // Bottom Poster Shelf (compact so zero scrolling is needed)
        HorizontalScrollView hsv = new HorizontalScrollView(this);
        hsv.setHorizontalScrollBarEnabled(false);
        LinearLayout shelf = new LinearLayout(this);
        shelf.setOrientation(LinearLayout.HORIZONTAL);
        shelf.setGravity(Gravity.CENTER_VERTICAL);

        for (int i = 0; i < games.size(); i++) {
            shelf.addView(buildPosterTile(games.get(i), i));
        }
        shelf.addView(buildAddTile());
        hsv.addView(shelf);

        LinearLayout.LayoutParams shelfLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, dp(126));
        shelfLp.topMargin = dp(4);
        host.addView(hsv, shelfLp);
    }

    private View buildPosterTile(final GameEntry entry, final int idx) {
        boolean sel = (idx == selectedIndex);
        FrameLayout tile = new FrameLayout(this);
        GradientDrawable bg = new GradientDrawable();
        bg.setColor(COL_SURFACE);
        bg.setCornerRadius(dp(10));
        bg.setStroke(sel ? dp(2) : dp(1), sel ? COL_WHITE : COL_BORDER);
        tile.setBackground(bg);
        clipRounded(tile, dp(10));

        if (entry.cover != null) {
            ImageView iv = new ImageView(this);
            iv.setScaleType(ImageView.ScaleType.CENTER_CROP);
            iv.setImageBitmap(entry.cover);
            tile.addView(iv, new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));
        } else {
            TextView init = new TextView(this);
            init.setText(makeInitials(entry.title));
            init.setTextColor(COL_MUTED);
            init.setTextSize(TypedValue.COMPLEX_UNIT_SP, 20);
            init.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
            init.setGravity(Gravity.CENTER);
            tile.addView(init, new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));
        }

        View bottomGrad = new View(this);
        bottomGrad.setBackground(new GradientDrawable(
                GradientDrawable.Orientation.BOTTOM_TOP,
                new int[]{Color.parseColor("#E6090B10"), Color.TRANSPARENT}));
        FrameLayout.LayoutParams gLp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, dp(48), Gravity.BOTTOM);
        tile.addView(bottomGrad, gLp);

        TextView label = new TextView(this);
        label.setText(cleanTitle(entry.title));
        label.setTextColor(COL_WHITE);
        label.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10.5f);
        label.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        label.setMaxLines(2);
        label.setEllipsize(TextUtils.TruncateAt.END);
        label.setPadding(dp(8), 0, dp(8), dp(7));
        tile.addView(label, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM));

        tile.setOnClickListener(v -> {
            if (selectedIndex == idx) {
                launchRuntime(entry);
            } else {
                selectedIndex = idx;
                refreshCurrentTab();
            }
        });

        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(dp(96), dp(124));
        lp.rightMargin = dp(10);
        tile.setLayoutParams(lp);
        return tile;
    }

    private View buildAddTile() {
        LinearLayout tile = new LinearLayout(this);
        tile.setOrientation(LinearLayout.VERTICAL);
        tile.setGravity(Gravity.CENTER);
        tile.setPadding(dp(8), dp(8), dp(8), dp(8));
        tile.setBackground(roundedRect(Color.parseColor("#14FFFFFF"), COL_BORDER, dp(10)));

        TextView plus = new TextView(this);
        plus.setText("+");
        plus.setTextColor(COL_WHITE);
        plus.setTextSize(TypedValue.COMPLEX_UNIT_SP, 24);
        plus.setGravity(Gravity.CENTER);
        tile.addView(plus, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT));

        TextView lbl = new TextView(this);
        lbl.setText("Add Game");
        lbl.setTextColor(COL_MUTED);
        lbl.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11);
        lbl.setGravity(Gravity.CENTER);
        LinearLayout.LayoutParams llp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        llp.topMargin = dp(4);
        tile.addView(lbl, llp);

        tile.setOnClickListener(v -> openGameFolderPicker());
        tile.setLayoutParams(new LinearLayout.LayoutParams(dp(96), dp(124)));
        return tile;
    }

    // -------------------------------------------------------------------------
    // SETTINGS TAB
    // -------------------------------------------------------------------------
    private void buildSettingsTab(LinearLayout host) {
        host.setPadding(dp(24), dp(10), dp(24), dp(14));

        LinearLayout cols = new LinearLayout(this);
        cols.setOrientation(LinearLayout.HORIZONTAL);

        // Left column: Driver & Runtime
        LinearLayout left = new LinearLayout(this);
        left.setOrientation(LinearLayout.VERTICAL);

        left.addView(sectionHeader("GRAPHICS DRIVER"));
        LinearLayout drvBox = panelBox();
        TextView drvName = new TextView(this);
        drvName.setText(activeDriverName);
        drvName.setTextColor(COL_WHITE);
        drvName.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14);
        drvName.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        drvBox.addView(drvName);

        LinearLayout drvBtns = new LinearLayout(this);
        drvBtns.setOrientation(LinearLayout.HORIZONTAL);
        LinearLayout.LayoutParams dbLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        dbLp.topMargin = dp(10);

        TextView imp = makeButton("Import Turnip (.zip / .so)", COL_GLASS, COL_WHITE, COL_BORDER, 12, 14, 8);
        imp.setOnClickListener(v -> openDriverPicker());
        drvBtns.addView(imp);

        if (!activeDriverPath.isEmpty()) {
            TextView rst = makeButton("Reset", Color.TRANSPARENT, COL_RED, COL_BORDER, 12, 12, 8);
            LinearLayout.LayoutParams rLp = new LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
            rLp.leftMargin = dp(8);
            rst.setOnClickListener(v -> {
                activeDriverName = "System Adreno Vulkan";
                activeDriverPath = "";
                savePersistedState();
                refreshCurrentTab();
            });
            drvBtns.addView(rst, rLp);
        }
        drvBox.addView(drvBtns, dbLp);
        left.addView(drvBox);

        left.addView(sectionHeader("FEXCORE CPU"));
        LinearLayout cpuBox = panelBox();
        LinearLayout row = new LinearLayout(this);
        row.setOrientation(LinearLayout.HORIZONTAL);
        row.setGravity(Gravity.CENTER_VERTICAL);

        TextView mbLbl = new TextView(this);
        mbLbl.setText("Multiblock JIT");
        mbLbl.setTextColor(COL_WHITE);
        mbLbl.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13);
        row.addView(mbLbl, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));

        Switch sw = new Switch(this);
        sw.setChecked(multiblockEnabled);
        sw.setOnCheckedChangeListener((b, checked) -> {
            multiblockEnabled = checked;
            savePersistedState();
        });
        row.addView(sw);
        cpuBox.addView(row);
        left.addView(cpuBox);

        left.addView(sectionHeader("CONTROLS & HUD"));
        LinearLayout ctrlBox = panelBox();

        // Virtual Gamepad toggle
        ctrlBox.addView(makeSwitchRow("Virtual Gamepad", gamepadEnabled, checked -> {
            gamepadEnabled = checked;
            savePersistedState();
        }));

        // Performance HUD toggle
        ctrlBox.addView(makeSwitchRow("Performance HUD", hudEnabled, checked -> {
            hudEnabled = checked;
            savePersistedState();
        }));

        // Opacity selector
        ctrlBox.addView(makeChoiceRow("Opacity",
                new String[]{"35%", "60%", "85%"},
                new int[]{35, 60, 85},
                gamepadOpacity,
                val -> {
                    gamepadOpacity = val;
                    savePersistedState();
                    refreshCurrentTab();
                }));

        // Size selector
        ctrlBox.addView(makeChoiceRow("Button Size",
                new String[]{"Compact", "Medium", "Large"},
                new int[]{85, 100, 115},
                gamepadScale,
                val -> {
                    gamepadScale = val;
                    savePersistedState();
                    refreshCurrentTab();
                }));

        left.addView(ctrlBox);

        ScrollView leftScroll = new ScrollView(this);
        leftScroll.setVerticalScrollBarEnabled(false);
        leftScroll.addView(left);
        LinearLayout.LayoutParams leftLp = new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.MATCH_PARENT, 0.46f);
        leftLp.rightMargin = dp(16);
        cols.addView(leftScroll, leftLp);

        // Right column: Runtime Logs
        LinearLayout right = new LinearLayout(this);
        right.setOrientation(LinearLayout.VERTICAL);

        right.addView(sectionHeader("RUNTIME LOGS"));
        LinearLayout logBox = panelBox();

        LinearLayout logBtns = new LinearLayout(this);
        logBtns.setOrientation(LinearLayout.HORIZONTAL);
        TextView dl = makeButton("Download Log", COL_WHITE, COL_BG, 0, 12, 16, 7);
        dl.setOnClickListener(v -> exportLogToDownloads());
        logBtns.addView(dl);

        TextView ref = makeButton("Refresh", COL_GLASS, COL_WHITE, COL_BORDER, 12, 14, 7);
        LinearLayout.LayoutParams refLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        refLp.leftMargin = dp(8);
        ref.setOnClickListener(v -> {
            if (logPreviewView != null) logPreviewView.setText(readTailLog(8192));
        });
        logBtns.addView(ref, refLp);

        TextView clr = makeButton("Clear", Color.TRANSPARENT, COL_MUTED, COL_BORDER, 12, 14, 7);
        LinearLayout.LayoutParams clrLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        clrLp.leftMargin = dp(8);
        clr.setOnClickListener(v -> {
            File f = getLogFile();
            if (f.exists()) f.delete();
            if (logPreviewView != null) logPreviewView.setText("Log cleared.");
        });
        logBtns.addView(clr, clrLp);
        logBox.addView(logBtns);

        ScrollView sv = new ScrollView(this);
        sv.setBackground(roundedRect(Color.parseColor("#CC05070B"), COL_BORDER, dp(8)));
        sv.setPadding(dp(10), dp(8), dp(10), dp(8));

        logPreviewView = new TextView(this);
        logPreviewView.setText(readTailLog(8192));
        logPreviewView.setTextColor(Color.parseColor("#CBD5E1"));
        logPreviewView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10.5f);
        logPreviewView.setTypeface(Typeface.MONOSPACE);
        sv.addView(logPreviewView);

        LinearLayout.LayoutParams svLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, 0, 1f);
        svLp.topMargin = dp(10);
        logBox.addView(sv, svLp);

        right.addView(logBox, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, 0, 1f));

        cols.addView(right, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.MATCH_PARENT, 0.54f));
        host.addView(cols, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, 0, 1f));
    }

    // -------------------------------------------------------------------------
    // ABOUT TAB
    // -------------------------------------------------------------------------
    private void buildAboutTab(LinearLayout host) {
        host.setPadding(dp(24), dp(10), dp(24), dp(14));

        LinearLayout cols = new LinearLayout(this);
        cols.setOrientation(LinearLayout.HORIZONTAL);

        LinearLayout left = new LinearLayout(this);
        left.setOrientation(LinearLayout.VERTICAL);
        left.addView(sectionHeader("ABOUT"));
        LinearLayout aboutBox = panelBox();

        TextView name = new TextView(this);
        name.setText("VIXemu for Android");
        name.setTextColor(COL_WHITE);
        name.setTextSize(TypedValue.COMPLEX_UNIT_SP, 18);
        name.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        aboutBox.addView(name);

        TextView desc = new TextView(this);
        desc.setText("Native single-process Xbox GDK compatibility layer for ARM64 Android powered by FEXCore JIT and Vulkan.");
        desc.setTextColor(COL_MUTED);
        desc.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f);
        LinearLayout.LayoutParams dLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        dLp.topMargin = dp(6);
        dLp.bottomMargin = dp(14);
        aboutBox.addView(desc, dLp);

        TextView gh = makeButton("Open GitHub", COL_WHITE, COL_BG, 0, 12, 18, 8);
        gh.setOnClickListener(v -> startActivity(new Intent(Intent.ACTION_VIEW,
                Uri.parse("https://github.com/zaidanfaiz/VIXemu"))));
        aboutBox.addView(gh);
        left.addView(aboutBox);

        LinearLayout.LayoutParams leftLp = new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.MATCH_PARENT, 0.45f);
        leftLp.rightMargin = dp(16);
        cols.addView(left, leftLp);

        LinearLayout right = new LinearLayout(this);
        right.setOrientation(LinearLayout.VERTICAL);
        right.addView(sectionHeader("DEVICE"));
        LinearLayout devBox = panelBox();

        ActivityManager am = (ActivityManager) getSystemService(ACTIVITY_SERVICE);
        ActivityManager.MemoryInfo mi = new ActivityManager.MemoryInfo();
        if (am != null) am.getMemoryInfo(mi);
        double freeGb = mi.availMem / (1024.0 * 1024.0 * 1024.0);
        double totalGb = mi.totalMem / (1024.0 * 1024.0 * 1024.0);

        StatFs sf = new StatFs(Environment.getDataDirectory().getPath());
        double freeSto = sf.getAvailableBytes() / (1024.0 * 1024.0 * 1024.0);
        double totalSto = sf.getTotalBytes() / (1024.0 * 1024.0 * 1024.0);

        String soc = Build.VERSION.SDK_INT >= Build.VERSION_CODES.S ? Build.SOC_MODEL : Build.HARDWARE;
        addKvRow(devBox, "Model", Build.MANUFACTURER + " " + Build.MODEL, COL_WHITE);
        addKvRow(devBox, "SoC / ABI", soc + "  \u00B7  " + Build.SUPPORTED_ABIS[0], COL_WHITE);
        addKvRow(devBox, "Android", "API " + Build.VERSION.SDK_INT + "  \u00B7  " + getKernelPageSize() + " B pages", COL_WHITE);
        addKvRow(devBox, "Vulkan", getVulkanVersionShort(), COL_GREEN);
        addKvRow(devBox, "Memory", String.format(Locale.US, "%.1f / %.1f GB free", freeGb, totalGb), COL_WHITE);
        addKvRow(devBox, "Storage", String.format(Locale.US, "%.1f / %.1f GB free", freeSto, totalSto), COL_WHITE);

        right.addView(devBox);
        cols.addView(right, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.MATCH_PARENT, 0.55f));
        host.addView(cols, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, 0, 1f));
    }

    // -------------------------------------------------------------------------
    // RUNTIME LAUNCH & LOGGING
    // -------------------------------------------------------------------------
    private void launchRuntime(GameEntry game) {
        writeLauncherCfg(game);
        appendLog("[LAUNCHER] Loading libvictory_android.so...");
        try {
            System.loadLibrary("victory_android");
            appendLog("[LAUNCHER] libvictory_android.so loaded -> starting NativeActivity");
        } catch (Throwable t) {
            appendLog("[LAUNCHER] dlopen failed: " + t.toString());
            Toast.makeText(this, "Native core failed to load — check Logs", Toast.LENGTH_LONG).show();
            currentTab = 1;
            refreshCurrentTab();
            return;
        }
        startActivity(new Intent(this, NativeActivity.class));
    }

    private void writeLauncherCfg(GameEntry game) {
        File dir = new File(getFilesDir(), "victory");
        if (!dir.exists()) dir.mkdirs();
        File cfg = new File(dir, "launcher.cfg");
        StringBuilder sb = new StringBuilder();
        sb.append("game_dir=").append(game != null ? game.folder.getAbsolutePath() : "").append("\n");
        sb.append("exe=").append(game != null && game.exe != null ? game.exe.getAbsolutePath() : "").append("\n");
        sb.append("driver=").append(activeDriverName).append("\n");
        sb.append("driver_so=").append(activeDriverPath).append("\n");
        sb.append("multiblock=").append(multiblockEnabled ? "true" : "false").append("\n");
        sb.append("gamepad_enabled=").append(gamepadEnabled ? "true" : "false").append("\n");
        sb.append("hud_enabled=").append(hudEnabled ? "true" : "false").append("\n");
        sb.append("gamepad_opacity=").append(gamepadOpacity).append("\n");
        sb.append("gamepad_scale=").append(gamepadScale).append("\n");
        try (FileOutputStream fos = new FileOutputStream(cfg)) {
            fos.write(sb.toString().getBytes(StandardCharsets.UTF_8));
        } catch (Exception e) {
            appendLog("[LAUNCHER] Failed writing launcher.cfg: " + e.getMessage());
        }
    }

    // -------------------------------------------------------------------------
    // FOLDER / DRIVER PICKERS & PERSISTENCE
    // -------------------------------------------------------------------------
    private void openGameFolderPicker() {
        Intent i = new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE);
        startActivityForResult(i, REQ_PICK_GAME_DIR);
    }

    private void openDriverPicker() {
        Intent i = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        i.addCategory(Intent.CATEGORY_OPENABLE);
        i.setType("*/*");
        startActivityForResult(i, REQ_PICK_DRIVER);
    }

    private void requestAllFilesAccess() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            try {
                Intent i = new Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION,
                        Uri.parse("package:" + getPackageName()));
                startActivityForResult(i, REQ_MANAGE_STORAGE);
            } catch (Exception e) {
                startActivityForResult(new Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION),
                        REQ_MANAGE_STORAGE);
            }
        }
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode == REQ_MANAGE_STORAGE) {
            refreshCurrentTab();
            return;
        }
        if (resultCode != RESULT_OK || data == null || data.getData() == null) return;
        Uri uri = data.getData();

        if (requestCode == REQ_PICK_GAME_DIR) {
            File resolved = resolveTreeUri(uri);
            if (resolved != null && resolved.isDirectory()) {
                addGameFolder(resolved);
                savePersistedState();
                selectedIndex = games.size() - 1;
                refreshCurrentTab();
            } else {
                Toast.makeText(this, "Could not resolve selected folder", Toast.LENGTH_SHORT).show();
            }
        } else if (requestCode == REQ_PICK_DRIVER) {
            installCustomDriver(uri);
        }
    }

    private void installCustomDriver(Uri uri) {
        String name = queryDisplayName(uri);
        File outDir = new File(getFilesDir(), "victory/drivers");
        if (!outDir.exists()) outDir.mkdirs();
        try (InputStream is = getContentResolver().openInputStream(uri)) {
            if (is == null) return;
            File installed = null;
            if (name.toLowerCase(Locale.US).endsWith(".zip")) {
                try (ZipInputStream zis = new ZipInputStream(is)) {
                    ZipEntry ze;
                    while ((ze = zis.getNextEntry()) != null) {
                        if (!ze.isDirectory() && ze.getName().endsWith(".so")) {
                            File dst = new File(outDir, new File(ze.getName()).getName());
                            try (FileOutputStream fos = new FileOutputStream(dst)) {
                                byte[] buf = new byte[16384];
                                int n;
                                while ((n = zis.read(buf)) > 0) fos.write(buf, 0, n);
                            }
                            if (installed == null || dst.getName().contains("vulkan")) {
                                installed = dst;
                            }
                        }
                    }
                }
            } else {
                File dst = new File(outDir, name);
                try (FileOutputStream fos = new FileOutputStream(dst)) {
                    byte[] buf = new byte[16384];
                    int n;
                    while ((n = is.read(buf)) > 0) fos.write(buf, 0, n);
                }
                installed = dst;
            }
            if (installed != null) {
                activeDriverName = installed.getName();
                activeDriverPath = installed.getAbsolutePath();
                savePersistedState();
                Toast.makeText(this, "Driver installed: " + activeDriverName, Toast.LENGTH_SHORT).show();
                refreshCurrentTab();
            } else {
                Toast.makeText(this, "No .so driver found in archive", Toast.LENGTH_SHORT).show();
            }
        } catch (Exception e) {
            Toast.makeText(this, "Driver import failed: " + e.getMessage(), Toast.LENGTH_LONG).show();
        }
    }

    private void addGameFolder(File folder) {
        for (int i = 0; i < games.size(); i++) {
            if (games.get(i).folder.equals(folder)) {
                selectedIndex = i;
                return;
            }
        }
        GameEntry e = new GameEntry();
        e.folder = folder;
        e.title = folder.getName();
        e.exe = findBestExe(folder, 0);
        e.cover = loadFolderCover(folder);
        games.add(e);
    }

    private void removeSelectedGame() {
        if (games.isEmpty() || selectedIndex >= games.size()) return;
        games.remove(selectedIndex);
        if (selectedIndex >= games.size()) selectedIndex = Math.max(0, games.size() - 1);
        savePersistedState();
        refreshCurrentTab();
    }

    private File findBestExe(File dir, int depth) {
        if (dir == null || !dir.isDirectory() || depth > 2) return null;
        File[] files = dir.listFiles();
        if (files == null) return null;
        File fallback = null;
        for (File f : files) {
            if (f.isFile() && f.getName().toLowerCase(Locale.US).endsWith(".exe")) {
                String n = f.getName().toLowerCase(Locale.US);
                if (!n.contains("unins") && !n.contains("crash") && !n.contains("redist")) {
                    return f;
                }
                if (fallback == null) fallback = f;
            }
        }
        for (File f : files) {
            if (f.isDirectory()) {
                File sub = findBestExe(f, depth + 1);
                if (sub != null) return sub;
            }
        }
        return fallback;
    }

    private Bitmap loadFolderCover(File dir) {
        String[] names = {
                "cover.jpg", "cover.png", "boxart.jpg", "boxart.png",
                "poster.jpg", "poster.png", "icon.png", "logo.png", "splash.png"
        };
        for (String n : names) {
            File f = new File(dir, n);
            if (f.isFile()) return decodeSampledBitmap(f, 512, 768);
        }
        File[] files = dir.listFiles();
        if (files != null) {
            for (File f : files) {
                String lower = f.getName().toLowerCase(Locale.US);
                if (f.isFile() && (lower.endsWith(".jpg") || lower.endsWith(".jpeg") || lower.endsWith(".png"))) {
                    return decodeSampledBitmap(f, 512, 768);
                }
            }
        }
        return null;
    }

    private Bitmap decodeSampledBitmap(File f, int reqW, int reqH) {
        try {
            BitmapFactory.Options o = new BitmapFactory.Options();
            o.inJustDecodeBounds = true;
            BitmapFactory.decodeFile(f.getAbsolutePath(), o);
            int sample = 1;
            while ((o.outWidth / sample) > reqW * 2 || (o.outHeight / sample) > reqH * 2) {
                sample *= 2;
            }
            BitmapFactory.Options o2 = new BitmapFactory.Options();
            o2.inSampleSize = sample;
            return BitmapFactory.decodeFile(f.getAbsolutePath(), o2);
        } catch (Exception ignored) {
            return null;
        }
    }

    private File resolveTreeUri(Uri treeUri) {
        try {
            String docId = DocumentsContract.getTreeDocumentId(treeUri);
            String[] parts = docId.split(":", 2);
            if (parts.length == 2 && "primary".equalsIgnoreCase(parts[0])) {
                return new File(Environment.getExternalStorageDirectory(), parts[1]);
            }
            if (parts.length == 2) {
                return new File("/storage/" + parts[0] + "/" + parts[1]);
            }
        } catch (Exception ignored) {
        }
        return null;
    }

    private String queryDisplayName(Uri uri) {
        try (Cursor c = getContentResolver().query(uri, null, null, null, null)) {
            if (c != null && c.moveToFirst()) {
                int idx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME);
                if (idx >= 0) return c.getString(idx);
            }
        } catch (Exception ignored) {
        }
        return "driver.so";
    }

    private void loadPersistedState() {
        var sp = getSharedPreferences("vixemu_launcher", MODE_PRIVATE);
        activeDriverName = sp.getString("driver_name", "System Adreno Vulkan");
        activeDriverPath = sp.getString("driver_path", "");
        multiblockEnabled = sp.getBoolean("multiblock", true);
        gamepadEnabled = sp.getBoolean("gamepad_enabled", true);
        hudEnabled = sp.getBoolean("hud_enabled", true);
        gamepadOpacity = sp.getInt("gamepad_opacity", 60);
        gamepadScale = sp.getInt("gamepad_scale", 100);
        Set<String> dirs = sp.getStringSet("game_dirs", new LinkedHashSet<>());
        games.clear();
        for (String p : dirs) {
            File f = new File(p);
            if (f.isDirectory()) addGameFolder(f);
        }
        selectedIndex = Math.min(sp.getInt("selected_idx", 0), Math.max(0, games.size() - 1));
    }

    private void savePersistedState() {
        Set<String> dirs = new LinkedHashSet<>();
        for (GameEntry g : games) dirs.add(g.folder.getAbsolutePath());
        getSharedPreferences("vixemu_launcher", MODE_PRIVATE).edit()
                .putString("driver_name", activeDriverName)
                .putString("driver_path", activeDriverPath)
                .putBoolean("multiblock", multiblockEnabled)
                .putBoolean("gamepad_enabled", gamepadEnabled)
                .putBoolean("hud_enabled", hudEnabled)
                .putInt("gamepad_opacity", gamepadOpacity)
                .putInt("gamepad_scale", gamepadScale)
                .putStringSet("game_dirs", dirs)
                .putInt("selected_idx", selectedIndex)
                .apply();
    }

    // -------------------------------------------------------------------------
    // LOGS & EXPORT
    // -------------------------------------------------------------------------
    private File getLogFile() {
        File dir = new File(getFilesDir(), "victory");
        if (!dir.exists()) dir.mkdirs();
        return new File(dir, "vixemu.log");
    }

    private void appendLog(String line) {
        try (FileOutputStream fos = new FileOutputStream(getLogFile(), true)) {
            fos.write((line + "\n").getBytes(StandardCharsets.UTF_8));
        } catch (Exception ignored) {
        }
    }

    /** Bytes kept from each end when the log is too large to export whole. */
    private static final int LOG_EXPORT_HEAD_BYTES = 1024 * 1024;
    private static final int LOG_EXPORT_TAIL_BYTES = 1024 * 1024;

    private static byte[] readLogRegion(File f, long offset, int length) throws IOException {
        byte[] out = new byte[length];
        try (FileInputStream fis = new FileInputStream(f)) {
            long skipped = 0;
            while (skipped < offset) {
                long s = fis.skip(offset - skipped);
                if (s <= 0) break;
                skipped += s;
            }
            int off = 0;
            byte[] buf = new byte[8192];
            int n;
            while (off < length && (n = fis.read(buf, 0, Math.min(buf.length, length - off))) > 0) {
                System.arraycopy(buf, 0, out, off, n);
                off += n;
            }
            if (off < length) {
                byte[] trimmed = new byte[off];
                System.arraycopy(out, 0, trimmed, 0, off);
                return trimmed;
            }
        }
        return out;
    }

    /**
     * Boot-time rows (`[SYSCALL]`, `[CACHE]`, `[TRACE]`) sit at the head of the
     * log while the fatal rows sit at the tail, so exporting only the tail threw
     * away the evidence the run exists to collect. Short logs are exported
     * whole; long ones keep both ends with the omitted byte count in between.
     */
    private String readLogForExport() {
        File f = getLogFile();
        if (!f.exists() || f.length() == 0) {
            return "No runtime logs yet. Launch a game or Self-Test, then return here.";
        }
        try {
            long len = f.length();
            long cap = (long) LOG_EXPORT_HEAD_BYTES + LOG_EXPORT_TAIL_BYTES;
            if (len <= cap) {
                return new String(readLogRegion(f, 0, (int) len), StandardCharsets.UTF_8);
            }
            String head = new String(readLogRegion(f, 0, LOG_EXPORT_HEAD_BYTES), StandardCharsets.UTF_8);
            String tail = new String(
                    readLogRegion(f, len - LOG_EXPORT_TAIL_BYTES, LOG_EXPORT_TAIL_BYTES),
                    StandardCharsets.UTF_8);
            return head
                    + "\n...[VIXemu: " + (len - cap) + " bytes omitted from the middle]...\n"
                    + tail;
        } catch (Exception e) {
            return "Failed reading log: " + e.getMessage();
        }
    }

    private String readTailLog(int maxBytes) {
        File f = getLogFile();
        if (!f.exists() || f.length() == 0) {
            return "No runtime logs yet. Launch a game or Self-Test, then return here.";
        }
        try (FileInputStream fis = new FileInputStream(f)) {
            long len = f.length();
            if (len > maxBytes) fis.skip(len - maxBytes);
            ByteArrayOutputStream baos = new ByteArrayOutputStream();
            byte[] buf = new byte[4096];
            int n;
            while ((n = fis.read(buf)) > 0) baos.write(buf, 0, n);
            return baos.toString(StandardCharsets.UTF_8);
        } catch (Exception e) {
            return "Failed reading log: " + e.getMessage();
        }
    }

    private void exportLogToDownloads() {
        String ts = new SimpleDateFormat("yyyyMMdd_HHmmss", Locale.US).format(new Date());
        String filename = "VIXemu_log_" + ts + ".txt";
        StringBuilder sb = new StringBuilder();
        sb.append("VIXemu Runtime Log Export\n");
        sb.append("Device: ").append(Build.MANUFACTURER).append(" ").append(Build.MODEL).append("\n");
        sb.append("Android API: ").append(Build.VERSION.SDK_INT)
                .append(" | PageSize: ").append(getKernelPageSize()).append("\n");
        sb.append("Vulkan: ").append(getVulkanVersionShort())
                .append(" | Driver: ").append(activeDriverName).append("\n");
        if (!games.isEmpty() && selectedIndex < games.size()) {
            GameEntry g = games.get(selectedIndex);
            sb.append("Selected GameDir: ").append(g.folder.getAbsolutePath()).append("\n");
            sb.append("Selected Exe: ").append(g.exe != null ? g.exe.getAbsolutePath() : "none").append("\n");
        }
        sb.append("------------------------------------------------------------\n");
        sb.append(readLogForExport()).append("\n");
        sb.append(collectRecentExitReasons());

        try {
            ContentValues cv = new ContentValues();
            cv.put(MediaStore.Downloads.DISPLAY_NAME, filename);
            cv.put(MediaStore.Downloads.MIME_TYPE, "text/plain");
            Uri uri = getContentResolver().insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, cv);
            if (uri != null) {
                try (OutputStream os = getContentResolver().openOutputStream(uri)) {
                    if (os != null) os.write(sb.toString().getBytes(StandardCharsets.UTF_8));
                }
                Toast.makeText(this, "Saved to Downloads/" + filename, Toast.LENGTH_LONG).show();
            }
        } catch (Exception e) {
            Toast.makeText(this, "Export failed: " + e.getMessage(), Toast.LENGTH_LONG).show();
        }
    }

    private String collectRecentExitReasons() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return "";
        StringBuilder sb = new StringBuilder("\n=== Android System Exit Reasons ===\n");
        try {
            ActivityManager am = (ActivityManager) getSystemService(ACTIVITY_SERVICE);
            if (am == null) return "";
            List<ApplicationExitInfo> list = am.getHistoricalProcessExitReasons(getPackageName(), 0, 3);
            for (ApplicationExitInfo info : list) {
                sb.append("reason=").append(info.getReason())
                        .append(" status/sig=").append(info.getStatus())
                        .append(" desc=").append(info.getDescription()).append("\n");
            }
        } catch (Exception ignored) {
        }
        return sb.toString();
    }

    // -------------------------------------------------------------------------
    // UI HELPERS
    // -------------------------------------------------------------------------
    private interface BoolCallback {
        void onChange(boolean value);
    }

    private interface IntCallback {
        void onChange(int value);
    }

    private LinearLayout makeSwitchRow(String label, boolean initial, final BoolCallback cb) {
        LinearLayout r = new LinearLayout(this);
        r.setOrientation(LinearLayout.HORIZONTAL);
        r.setGravity(Gravity.CENTER_VERTICAL);
        r.setPadding(0, dp(4), 0, dp(4));

        TextView tv = new TextView(this);
        tv.setText(label);
        tv.setTextColor(COL_WHITE);
        tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f);
        r.addView(tv, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));

        Switch sw = new Switch(this);
        sw.setChecked(initial);
        sw.setOnCheckedChangeListener((b, checked) -> cb.onChange(checked));
        r.addView(sw);
        return r;
    }

    private LinearLayout makeChoiceRow(String label, String[] names, final int[] values, int current, final IntCallback cb) {
        LinearLayout r = new LinearLayout(this);
        r.setOrientation(LinearLayout.HORIZONTAL);
        r.setGravity(Gravity.CENTER_VERTICAL);
        r.setPadding(0, dp(6), 0, dp(4));

        TextView tv = new TextView(this);
        tv.setText(label);
        tv.setTextColor(COL_MUTED);
        tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        r.addView(tv, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));

        for (int i = 0; i < names.length; i++) {
            final int val = values[i];
            boolean sel = (val == current);
            TextView pill = makeButton(
                    names[i],
                    sel ? COL_WHITE : COL_GLASS,
                    sel ? COL_BG : COL_WHITE,
                    sel ? 0 : COL_BORDER,
                    11,
                    10,
                    5);
            pill.setOnClickListener(v -> cb.onChange(val));
            LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
            lp.leftMargin = dp(6);
            r.addView(pill, lp);
        }
        return r;
    }

    private TextView sectionHeader(String text) {
        TextView tv = new TextView(this);
        tv.setText(text);
        tv.setTextColor(COL_MUTED);
        tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10.5f);
        tv.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        tv.setLetterSpacing(0.10f);
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        lp.topMargin = dp(8);
        lp.bottomMargin = dp(6);
        tv.setLayoutParams(lp);
        return tv;
    }

    private LinearLayout panelBox() {
        LinearLayout box = new LinearLayout(this);
        box.setOrientation(LinearLayout.VERTICAL);
        box.setBackground(roundedRect(Color.parseColor("#B0121620"), COL_BORDER, dp(12)));
        box.setPadding(dp(16), dp(14), dp(16), dp(14));
        return box;
    }

    private void addKvRow(LinearLayout parent, String k, String v, int vColor) {
        LinearLayout r = new LinearLayout(this);
        r.setOrientation(LinearLayout.HORIZONTAL);
        r.setPadding(0, dp(5), 0, dp(5));

        TextView kt = new TextView(this);
        kt.setText(k);
        kt.setTextColor(COL_MUTED);
        kt.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f);
        r.addView(kt, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 0.38f));

        TextView vt = new TextView(this);
        vt.setText(v);
        vt.setTextColor(vColor);
        vt.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f);
        vt.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        vt.setGravity(Gravity.END);
        r.addView(vt, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 0.62f));

        parent.addView(r);
    }

    private TextView makeButton(String text, int bg, int fg, int border, int sp, int padH, int padV) {
        TextView b = new TextView(this);
        b.setText(text);
        b.setTextColor(fg);
        b.setTextSize(TypedValue.COMPLEX_UNIT_SP, sp);
        b.setTypeface(Typeface.SANS_SERIF, Typeface.BOLD);
        b.setBackground(roundedRect(bg, border, dp(20)));
        b.setPadding(dp(padH), dp(padV), dp(padH), dp(padV));
        b.setGravity(Gravity.CENTER);
        return b;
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

    private String cleanTitle(String raw) {
        if (raw == null || raw.isEmpty()) return "Untitled";
        return raw.replace('_', ' ')
                .replaceAll("(?<=[A-Za-z0-9])\\.(?=[A-Za-z])", " ")
                .trim();
    }

    private String makeInitials(String name) {
        if (name == null || name.isEmpty()) return "VX";
        String[] parts = name.trim().split("[\\s_\\.\\-]+");
        if (parts.length >= 2 && !parts[0].isEmpty() && !parts[1].isEmpty()) {
            return ("" + parts[0].charAt(0) + parts[1].charAt(0)).toUpperCase(Locale.US);
        }
        return name.substring(0, Math.min(2, name.length())).toUpperCase(Locale.US);
    }

    private String getVulkanVersionShort() {
        try {
            FeatureInfo[] features = getPackageManager().getSystemAvailableFeatures();
            if (features != null) {
                for (FeatureInfo f : features) {
                    if (PackageManager.FEATURE_VULKAN_HARDWARE_VERSION.equals(f.name)) {
                        int v = f.version;
                        int maj = (v >> 22) & 0x3FF;
                        int min = (v >> 12) & 0x3FF;
                        int pat = v & 0xFFF;
                        return "Vulkan " + maj + "." + min + "." + pat;
                    }
                }
            }
        } catch (Exception ignored) {
        }
        return "Vulkan 1.1+";
    }

    private long getKernelPageSize() {
        try {
            return Os.sysconf(OsConstants._SC_PAGESIZE);
        } catch (Exception e) {
            return 4096;
        }
    }

    private int dp(int v) {
        return Math.round(v * getResources().getDisplayMetrics().density);
    }
}
