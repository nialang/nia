// SPDX-License-Identifier: GPL-3.0-or-later
const vscode = require("vscode");
const { LanguageClient } = require("vscode-languageclient/node");
const { execFile } = require("node:child_process");
const { promisify } = require("node:util");

let client;
let starting;
let restarting;
let deactivating = false;
let output;
const execFileAsync = promisify(execFile);

function startClient() {
    if (deactivating) return Promise.resolve();
    if (client) return Promise.resolve();
    if (starting) return starting;
    starting = startClientInstance().finally(() => { starting = undefined; });
    return starting;
}

async function startClientInstance() {
    const config = vscode.workspace.getConfiguration("nia.server");
    const root = config.get("resourceRoot");
    const args = root ? ["--resource-root", root] : [];
    const next = new LanguageClient(
        "nia",
        "Nia Language Server",
        { command: config.get("path", "nia-lsp"), args, options: { windowsHide: true } },
        {
            documentSelector: [{ scheme: "file", language: "nia" }],
            outputChannel: output,
            traceOutputChannel: output,
        },
    );
    client = next;
    try {
        await next.start();
    } catch (error) {
        if (client === next) client = undefined;
        output.appendLine(`Failed to start nia-lsp: ${error.message}`);
        const action = await vscode.window.showErrorMessage(
            `Nia language server could not start. Check nia.server.path and the server output.`,
            "Open Settings",
            "Show Output",
        );
        if (action === "Open Settings") {
            await vscode.commands.executeCommand("workbench.action.openSettings", "nia.server.path");
        } else if (action === "Show Output") {
            output.show(true);
        }
    }
}

function restartClient() {
    if (deactivating) return Promise.resolve();
    if (restarting) return restarting;
    restarting = (async () => {
        if (starting) await starting;
        const previous = client;
        client = undefined;
        if (previous) await previous.stop();
        await startClient();
    })().finally(() => { restarting = undefined; });
    return restarting;
}

async function activate(context) {
    deactivating = false;
    output = vscode.window.createOutputChannel("Nia Language Server");
    context.subscriptions.push(output);
    context.subscriptions.push(vscode.commands.registerCommand("nia.restartServer", async () => {
        await restartClient();
    }));
    context.subscriptions.push(vscode.commands.registerCommand("nia.showServerOutput", () => output.show(true)));
    context.subscriptions.push(vscode.commands.registerCommand("nia.serverVersion", async () => {
        const command = vscode.workspace.getConfiguration("nia.server").get("path", "nia-lsp");
        try {
            const { stdout, stderr } = await execFileAsync(command, ["--version"], { windowsHide: true });
            const version = (stdout || stderr).trim();
            output.appendLine(`${command} --version: ${version}`);
            await vscode.window.showInformationMessage(version || "nia-lsp returned no version.");
        } catch (error) {
            output.appendLine(`Failed to query nia-lsp version: ${error.message}`);
            await vscode.window.showErrorMessage(`Could not query nia-lsp version. ${error.message}`, "Show Output").then(action => {
                if (action === "Show Output") output.show(true);
            });
        }
    }));
    await startClient();
}

async function deactivate() {
    deactivating = true;
    if (restarting) await restarting;
    if (starting) await starting;
    const current = client;
    client = undefined;
    if (current) await current.stop();
}

module.exports = { activate, deactivate };
