const fs = require('node:fs');
const path = require('node:path');
module.exports = function embeddedHtml() {
  const source = fs.readFileSync(path.join(__dirname, '../../src/ui/web.rs'), 'utf8');
  const start = source.indexOf('r#"');
  const end = source.lastIndexOf('"#;');
  if (start < 0 || end <= start) throw new Error('embedded dashboard raw string is missing');
  return source.slice(start + 3, end);
};
