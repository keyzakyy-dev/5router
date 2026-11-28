# 🏠 Localhost Deployment

Run 5Router on your local machine for development and personal use.

---

## 📦 Installation

Install 5Router globally via npm:

```bash
npm install -g 5router
```

**Requirements:**
- Node.js 20 or higher
- npm 9 or higher

---

## 🚀 Starting the Server

Start 5Router with a single command:

```bash
5router
```

The dashboard will automatically open in your browser at `http://localhost:3000`

**Default Configuration:**
- **Dashboard**: `http://localhost:3000`
- **API Endpoint**: `http://localhost:60606/v1`
- **Data Directory**: `~/.5router`

---

## 🔧 Configuration

### Custom Data Directory

Set a custom data directory using environment variable:

```bash
DATA_DIR=/path/to/data 5router
```

### Custom Port

The API port (60606) and dashboard port (3000) are configured in the application. To change them, you'll need to modify the source code or use environment variables if supported.

---

## 🛑 Stopping the Server

Press `Ctrl+C` in the terminal where 5Router is running.

```bash
# In the terminal running 5router
^C  # Press Ctrl+C
```

The server will gracefully shut down and save all data.

---

## 🔄 Restarting the Server

Simply run the start command again:

```bash
5router
```

All your configurations, API keys, and combos are preserved in the data directory.

---

## 📊 Updating 5Router

Update to the latest version:

```bash
npm update -g 5router
```

Check your current version:

```bash
npm list -g 5router
```

---

## 🔍 Troubleshooting

### Port Already in Use

If port 60606 or 3000 is already in use:

```bash
# Find process using the port (macOS/Linux)
lsof -i :60606
lsof -i :3000

# Kill the process
kill -9 <PID>
```

### Permission Errors

If you encounter permission errors during installation:

```bash
# Use sudo (not recommended)
sudo npm install -g 5router

# Or fix npm permissions (recommended)
mkdir ~/.npm-global
npm config set prefix '~/.npm-global'
echo 'export PATH=~/.npm-global/bin:$PATH' >> ~/.bashrc
source ~/.bashrc
```

### Data Directory Issues

If the data directory is not accessible:

```bash
# Check permissions
ls -la ~/.5router

# Fix permissions
chmod 755 ~/.5router
```

---

## 📁 Data Directory Structure

```
~/.5router/
├── db.json           # Main database (providers, combos, settings)
├── logs/             # Application logs
└── cache/            # Temporary cache files
```

**Backup Your Data:**

```bash
# Backup
cp -r ~/.5router ~/.5router.backup

# Restore
cp -r ~/.5router.backup ~/.5router
```

---

## 🔗 Next Steps

- [Connect Providers](/providers/subscription.md)
- [Create Combos](/features/combos.md)
- [Integrate with CLI Tools](/integration/cursor.md)
