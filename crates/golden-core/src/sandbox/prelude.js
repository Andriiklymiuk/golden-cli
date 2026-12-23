// golden-core JS prelude. Provides the pm.test runtime and a Chai-BDD subset for
// pm.expect. Native bindings (pm.response/request/environment/... and __pm_record)
// are injected from Rust BEFORE this prelude is evaluated.

(function () {
  // ---- atob / btoa (base64 over latin1); quickjs ships neither ------------
  (function () {
    var T = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
    if (typeof globalThis.btoa === 'undefined') {
      globalThis.btoa = function (s) {
        s = String(s);
        var out = '', i = 0;
        for (; i + 2 < s.length; i += 3) {
          var n = (s.charCodeAt(i) << 16) | (s.charCodeAt(i + 1) << 8) | s.charCodeAt(i + 2);
          out += T[(n >> 18) & 63] + T[(n >> 12) & 63] + T[(n >> 6) & 63] + T[n & 63];
        }
        var rem = s.length - i;
        if (rem === 1) {
          var a = s.charCodeAt(i) << 16;
          out += T[(a >> 18) & 63] + T[(a >> 12) & 63] + '==';
        } else if (rem === 2) {
          var b = (s.charCodeAt(i) << 16) | (s.charCodeAt(i + 1) << 8);
          out += T[(b >> 18) & 63] + T[(b >> 12) & 63] + T[(b >> 6) & 63] + '=';
        }
        return out;
      };
    }
    if (typeof globalThis.atob === 'undefined') {
      globalThis.atob = function (b) {
        b = String(b).replace(/=+$/, '');
        var out = '', bits = 0, val = 0;
        for (var i = 0; i < b.length; i++) {
          var idx = T.indexOf(b.charAt(i));
          if (idx === -1) continue;
          val = (val << 6) | idx; bits += 6;
          if (bits >= 8) { bits -= 8; out += String.fromCharCode((val >> bits) & 0xff); }
        }
        return out;
      };
    }
  })();

  // ---- pm.test -------------------------------------------------------------
  // __pm_record(name, passed, error|null) is a native fn that pushes into the
  // Rust-side collector.
  function failureMessage(e) {
    return (e && e.message != null) ? String(e.message) : String(e);
  }

  function defineGlobal(name, value) {
    Object.defineProperty(globalThis, name, { value: value, writable: true, configurable: true, enumerable: false });
  }

  function defineLazyGlobal(name, load) {
    Object.defineProperty(globalThis, name, {
      configurable: true,
      enumerable: false,
      get: function () { return load(); },
      set: function (value) { defineGlobal(name, value); },
    });
  }

  pm.test = function (name, fn) {
    var outcome;
    try {
      outcome = fn();
    } catch (e) {
      __pm_record(String(name), false, failureMessage(e), false);
      return;
    }
    if (outcome && typeof outcome.then === 'function') {
      outcome.then(
        function () { __pm_record(String(name), true, null, false); },
        function (e) { __pm_record(String(name), false, failureMessage(e), false); }
      );
    } else {
      __pm_record(String(name), true, null, false);
    }
  };
  pm.test.skip = function (name) { __pm_record(String(name), true, null, true); };

  // ---- pm.expect backed by bundled chai 4.4.1 (spike-validated under rquickjs).
  // chai.js is prepended to the prelude at build time via include_str! concat.
  pm.expect = chai.expect;

  // ---- Register Postman-style .to.have.status(n) chai plugin ----------------
  // Stock chai 4.4.1 has no .status assertion; Postman adds it via chai.use().
  // The subject of pm.response.to is pm.response (has a .code property).
  chai.use(function (ch, utils) {
    ch.Assertion.addMethod('status', function (expected) {
      var obj = this._obj;
      var isResponseLike = obj && typeof obj === 'object' && 'code' in obj;
      if (typeof expected === 'string' && isResponseLike) {
        this.assert(
          obj.status === expected,
          'expected response to have status reason #{exp} but got #{act}',
          'expected response not to have status reason #{exp}',
          expected,
          obj.status
        );
        return;
      }
      var actual = isResponseLike ? obj.code : obj;
      this.assert(
        actual === expected,
        'expected response to have status #{exp} but got #{act}',
        'expected response not to have status #{exp}',
        expected,
        actual
      );
    });

    function isResponse(obj) {
      return obj && typeof obj === 'object' && 'code' in obj && typeof obj.text === 'function';
    }

    // Postman status-class getters: pm.response.to.be.ok / .success / .notFound ...
    var classes = {
      info: function (c) { return c >= 100 && c < 200; },
      success: function (c) { return c >= 200 && c < 300; },
      redirection: function (c) { return c >= 300 && c < 400; },
      clientError: function (c) { return c >= 400 && c < 500; },
      serverError: function (c) { return c >= 500 && c < 600; },
      error: function (c) { return c >= 400 && c < 600; },
      accepted: function (c) { return c === 202; },
      badRequest: function (c) { return c === 400; },
      unauthorized: function (c) { return c === 401; },
      forbidden: function (c) { return c === 403; },
      notFound: function (c) { return c === 404; },
      rateLimited: function (c) { return c === 429; }
    };
    Object.keys(classes).forEach(function (name) {
      ch.Assertion.addProperty(name, function () {
        var code = this._obj && this._obj.code;
        this.assert(
          classes[name](code),
          'expected response to be ' + name + ' but got ' + code,
          'expected response not to be ' + name + ' but got ' + code
        );
      });
    });
    // chai's own `ok` is plain truthiness; on a response Postman means "status 200".
    ch.Assertion.overwriteProperty('ok', function (_super) {
      return function () {
        if (!isResponse(this._obj)) return _super.call(this);
        var code = this._obj.code;
        this.assert(
          code === 200,
          'expected response to have status 200 but got ' + code,
          'expected response not to have status 200'
        );
      };
    });

    ch.Assertion.addProperty('json', function () {
      var type = String(this._obj.headers.get('content-type') || '');
      this.assert(/json/i.test(type), 'expected response to be JSON but content type is ' + type, 'expected response not to be JSON');
    });
    ch.Assertion.addProperty('withBody', function () {
      this.assert(this._obj.text().length > 0, 'expected response to have a body', 'expected response not to have a body');
    });
    ch.Assertion.addProperty('withoutBody', function () {
      this.assert(this._obj.text().length === 0, 'expected response not to have a body', 'expected response to have a body');
    });

    ch.Assertion.addMethod('header', function (name, expected) {
      var actual = this._obj.headers.get(name);
      this.assert(
        actual !== undefined,
        'expected response to have header ' + name,
        'expected response not to have header ' + name
      );
      if (arguments.length > 1) {
        this.assert(
          actual === expected,
          'expected header ' + name + ' to be #{exp} but got #{act}',
          'expected header ' + name + ' not to be #{exp}',
          expected,
          actual
        );
      }
    });

    ch.Assertion.addMethod('body', function (expected) {
      var text = this._obj.text();
      if (arguments.length === 0) {
        this.assert(text.length > 0, 'expected response to have a body', 'expected response not to have a body');
      } else if (expected instanceof RegExp) {
        this.assert(expected.test(text), 'expected response body to match ' + expected, 'expected response body not to match ' + expected);
      } else {
        this.assert(text === expected, 'expected response body to be #{exp} but got #{act}', 'expected response body not to be #{exp}', expected, text);
      }
    });

    ch.Assertion.addMethod('jsonBody', function () {
      var parsed = true;
      try { JSON.parse(this._obj.text()); } catch (e) { parsed = false; }
      this.assert(parsed, 'expected response body to be valid JSON', 'expected response body not to be valid JSON');
    });

    ch.Assertion.addMethod('jsonSchema', function (schema) {
      var data = isResponse(this._obj) ? JSON.parse(this._obj.text()) : this._obj;
      var errors = validateSchema(schema, data, '$', schema);
      this.assert(
        errors.length === 0,
        'expected data to satisfy schema but found: ' + errors.slice(0, 5).join('; '),
        'expected data not to satisfy schema'
      );
    });
  });

  // ---- JSON Schema (the draft-07 subset real collections use) ---------------
  // Unknown keywords are ignored, as the spec says; a $ref that cannot be
  // resolved is an error so a schema never passes by accident.
  function typeOf(v) {
    if (v === null) return 'null';
    if (Array.isArray(v)) return 'array';
    if (typeof v === 'number') return (isFinite(v) && Math.floor(v) === v) ? 'integer' : 'number';
    return typeof v;
  }

  function matchesType(v, t) {
    var actual = typeOf(v);
    return actual === t || (t === 'number' && actual === 'integer');
  }

  function deepEqual(a, b) {
    return JSON.stringify(a) === JSON.stringify(b);
  }

  function resolveRef(ref, root) {
    if (typeof ref !== 'string' || ref.charAt(0) !== '#') return undefined;
    var node = root;
    var parts = ref.slice(1).split('/');
    for (var i = 0; i < parts.length; i++) {
      if (parts[i] === '') continue;
      var key = parts[i].replace(/~1/g, '/').replace(/~0/g, '~');
      if (node === null || typeof node !== 'object' || !(key in node)) return undefined;
      node = node[key];
    }
    return node;
  }

  function validateSchema(schema, data, path, root) {
    var errors = [];
    if (schema === true || schema === undefined || schema === null) return errors;
    if (schema === false) return [path + ' is not allowed'];
    if (typeof schema !== 'object') return errors;
    var i, key;

    if (schema.$ref !== undefined) {
      var target = resolveRef(schema.$ref, root);
      if (target === undefined) return [path + ' uses unresolved $ref ' + schema.$ref];
      return validateSchema(target, data, path, root);
    }

    if (schema.type !== undefined) {
      var types = Array.isArray(schema.type) ? schema.type : [schema.type];
      var ok = false;
      for (i = 0; i < types.length; i++) if (matchesType(data, types[i])) ok = true;
      if (!ok) errors.push(path + ' should be ' + types.join('|') + ' but is ' + typeOf(data));
    }
    if (schema.enum !== undefined) {
      var found = false;
      for (i = 0; i < schema.enum.length; i++) if (deepEqual(schema.enum[i], data)) found = true;
      if (!found) errors.push(path + ' should be one of ' + JSON.stringify(schema.enum));
    }
    if (schema.const !== undefined && !deepEqual(schema.const, data)) {
      errors.push(path + ' should equal ' + JSON.stringify(schema.const));
    }

    if (typeof data === 'number') {
      if (schema.minimum !== undefined && data < schema.minimum) errors.push(path + ' should be >= ' + schema.minimum);
      if (schema.maximum !== undefined && data > schema.maximum) errors.push(path + ' should be <= ' + schema.maximum);
      if (typeof schema.exclusiveMinimum === 'number' && data <= schema.exclusiveMinimum) errors.push(path + ' should be > ' + schema.exclusiveMinimum);
      if (typeof schema.exclusiveMaximum === 'number' && data >= schema.exclusiveMaximum) errors.push(path + ' should be < ' + schema.exclusiveMaximum);
      if (schema.multipleOf !== undefined && Math.abs(data / schema.multipleOf - Math.round(data / schema.multipleOf)) > 1e-9) {
        errors.push(path + ' should be a multiple of ' + schema.multipleOf);
      }
    }

    if (typeof data === 'string') {
      if (schema.minLength !== undefined && data.length < schema.minLength) errors.push(path + ' should have at least ' + schema.minLength + ' characters');
      if (schema.maxLength !== undefined && data.length > schema.maxLength) errors.push(path + ' should have at most ' + schema.maxLength + ' characters');
      if (schema.pattern !== undefined && !(new RegExp(schema.pattern)).test(data)) errors.push(path + ' should match ' + schema.pattern);
    }

    if (Array.isArray(data)) {
      if (schema.minItems !== undefined && data.length < schema.minItems) errors.push(path + ' should have at least ' + schema.minItems + ' items');
      if (schema.maxItems !== undefined && data.length > schema.maxItems) errors.push(path + ' should have at most ' + schema.maxItems + ' items');
      if (schema.uniqueItems) {
        var seen = {};
        for (i = 0; i < data.length; i++) {
          var sig = JSON.stringify(data[i]);
          if (seen[sig]) { errors.push(path + ' should have unique items'); break; }
          seen[sig] = true;
        }
      }
      if (Array.isArray(schema.items)) {
        for (i = 0; i < data.length; i++) {
          var sub = i < schema.items.length ? schema.items[i] : schema.additionalItems;
          errors = errors.concat(validateSchema(sub, data[i], path + '[' + i + ']', root));
        }
      } else if (schema.items !== undefined) {
        for (i = 0; i < data.length; i++) {
          errors = errors.concat(validateSchema(schema.items, data[i], path + '[' + i + ']', root));
        }
      }
      if (schema.contains !== undefined) {
        var any = false;
        for (i = 0; i < data.length; i++) if (validateSchema(schema.contains, data[i], path, root).length === 0) any = true;
        if (!any) errors.push(path + ' should contain a matching item');
      }
    }

    if (typeOf(data) === 'object') {
      var keys = Object.keys(data);
      var props = schema.properties || {};
      var patterns = schema.patternProperties || {};
      if (Array.isArray(schema.required)) {
        for (i = 0; i < schema.required.length; i++) {
          if (!(schema.required[i] in data)) errors.push(path + ' should have property ' + schema.required[i]);
        }
      }
      if (schema.minProperties !== undefined && keys.length < schema.minProperties) errors.push(path + ' should have at least ' + schema.minProperties + ' properties');
      if (schema.maxProperties !== undefined && keys.length > schema.maxProperties) errors.push(path + ' should have at most ' + schema.maxProperties + ' properties');
      for (i = 0; i < keys.length; i++) {
        key = keys[i];
        var known = false;
        if (key in props) {
          known = true;
          errors = errors.concat(validateSchema(props[key], data[key], path + '.' + key, root));
        }
        for (var pattern in patterns) {
          if ((new RegExp(pattern)).test(key)) {
            known = true;
            errors = errors.concat(validateSchema(patterns[pattern], data[key], path + '.' + key, root));
          }
        }
        if (!known && schema.additionalProperties !== undefined) {
          if (schema.additionalProperties === false) errors.push(path + ' should not have property ' + key);
          else errors = errors.concat(validateSchema(schema.additionalProperties, data[key], path + '.' + key, root));
        }
      }
    }

    if (Array.isArray(schema.allOf)) {
      for (i = 0; i < schema.allOf.length; i++) errors = errors.concat(validateSchema(schema.allOf[i], data, path, root));
    }
    if (Array.isArray(schema.anyOf)) {
      var anyOk = false;
      for (i = 0; i < schema.anyOf.length; i++) if (validateSchema(schema.anyOf[i], data, path, root).length === 0) anyOk = true;
      if (!anyOk) errors.push(path + ' should match at least one schema in anyOf');
    }
    if (Array.isArray(schema.oneOf)) {
      var count = 0;
      for (i = 0; i < schema.oneOf.length; i++) if (validateSchema(schema.oneOf[i], data, path, root).length === 0) count++;
      if (count !== 1) errors.push(path + ' should match exactly one schema in oneOf, matched ' + count);
    }
    if (schema.not !== undefined && validateSchema(schema.not, data, path, root).length === 0) {
      errors.push(path + ' should not match the schema in not');
    }
    return errors;
  }

  // ---- shared helpers -------------------------------------------------------
  function utf8Bytes(text) {
    var out = [];
    for (var i = 0; i < text.length; i++) {
      var c = text.codePointAt(i);
      if (c > 0xffff) i++;
      if (c < 0x80) out.push(c);
      else if (c < 0x800) out.push(0xc0 | (c >> 6), 0x80 | (c & 63));
      else if (c < 0x10000) out.push(0xe0 | (c >> 12), 0x80 | ((c >> 6) & 63), 0x80 | (c & 63));
      else out.push(0xf0 | (c >> 18), 0x80 | ((c >> 12) & 63), 0x80 | ((c >> 6) & 63), 0x80 | (c & 63));
    }
    return out;
  }

  function utf8Text(bytes) {
    var out = '';
    for (var i = 0; i < bytes.length; i++) {
      var b = bytes[i], c;
      if (b < 0x80) c = b;
      else if (b < 0xe0) c = ((b & 31) << 6) | (bytes[++i] & 63);
      else if (b < 0xf0) c = ((b & 15) << 12) | ((bytes[++i] & 63) << 6) | (bytes[++i] & 63);
      else c = ((b & 7) << 18) | ((bytes[++i] & 63) << 12) | ((bytes[++i] & 63) << 6) | (bytes[++i] & 63);
      out += String.fromCodePoint(c);
    }
    return out;
  }

  function headerStore(pairs) {
    var list = [];
    var origins = new Map();
    for (var i = 0; i < (pairs || []).length; i++) {
      var entry = { key: pairs[i][0], value: pairs[i][1] };
      origins.set(entry, { index: i, key: entry.key, value: entry.value });
      list.push(entry);
    }
    function untouchedIndex(entry) {
      var origin = origins.get(entry);
      return (origin && origin.key === entry.key && origin.value === entry.value) ? origin.index : null;
    }
    function indexOf(name) {
      var want = String(name).toLowerCase();
      for (var i = 0; i < list.length; i++) if (String(list[i].key).toLowerCase() === want) return i;
      return -1;
    }
    function toHeader(header, value) {
      if (header && typeof header === 'object') {
        if (header.key == null) return null;
        return { key: String(header.key), value: String(header.value == null ? '' : header.value) };
      }
      if (typeof header !== 'string') return null;
      if (value !== undefined) return { key: header, value: String(value) };
      var colon = header.indexOf(':');
      if (colon < 0) return null;
      return { key: header.slice(0, colon).trim(), value: header.slice(colon + 1).trim() };
    }
    return {
      list: list,
      untouchedIndex: untouchedIndex,
      api: {
        get: function (name) { var i = indexOf(name); return i < 0 ? undefined : list[i].value; },
        has: function (name) { return indexOf(name) >= 0; },
        add: function (header, value) { var h = toHeader(header, value); if (h) list.push(h); },
        upsert: function (header, value) {
          var h = toHeader(header, value);
          if (!h) return;
          var i = indexOf(h.key);
          if (i < 0) list.push(h); else list[i].value = h.value;
        },
        remove: function (name) {
          for (var i = list.length - 1; i >= 0; i--) {
            if (String(list[i].key).toLowerCase() === String(name).toLowerCase()) list.splice(i, 1);
          }
        },
        toObject: function () { var out = {}; list.forEach(function (h) { out[h.key] = h.value; }); return out; },
        each: function (fn) { list.forEach(function (h) { fn(h); }); },
        all: function () { return list.slice(); },
        count: function () { return list.length; },
      },
    };
  }

  function splitUrl(url) {
    var text = String(url);
    var hash = text.indexOf('#');
    if (hash >= 0) text = text.slice(0, hash);
    var mark = text.indexOf('?');
    var query = mark >= 0 ? text.slice(mark + 1) : '';
    var base = mark >= 0 ? text.slice(0, mark) : text;
    var parts = /^(?:[a-z][a-z0-9+.-]*:\/\/)?([^\/]*)(.*)$/i.exec(base) || ['', '', ''];
    var host = parts[1].replace(/^.*@/, '').replace(/:\d+$/, '');
    return { host: host, path: parts[2] || '/', query: query };
  }

  function queryPairs(query) {
    var out = [];
    String(query).split('&').forEach(function (pair) {
      if (!pair) return;
      var eq = pair.indexOf('=');
      out.push({ key: eq < 0 ? pair : pair.slice(0, eq), value: eq < 0 ? '' : pair.slice(eq + 1) });
    });
    return out;
  }

  function withQuery(url, pairs) {
    var text = String(url);
    var hash = text.indexOf('#');
    var fragment = hash >= 0 ? text.slice(hash) : '';
    if (hash >= 0) text = text.slice(0, hash);
    var mark = text.indexOf('?');
    var base = mark >= 0 ? text.slice(0, mark) : text;
    var query = pairs.map(function (p) { return p.key + '=' + p.value; }).join('&');
    return base + (query ? '?' + query : '') + fragment;
  }

  // ---- pm.request ----------------------------------------------------------
  // url and body stay plain strings, as scripts written for golden expect; the
  // object-style accessors other runners offer hang off String.prototype.
  var requestHeaders;
  (function () {
    var rq = (typeof __pm_request !== "undefined") ? __pm_request : {};
    requestHeaders = headerStore(rq.__header_list);

    function isRequestUrl(text) { return String(text) === String(pm.request.url); }
    function toPairs(params) {
      if (typeof params === 'string') return queryPairs(params);
      if (Array.isArray(params)) return params.map(function (p) { return { key: String(p.key), value: String(p.value == null ? '' : p.value) }; });
      if (params && typeof params === 'object' && params.key != null) return [{ key: String(params.key), value: String(params.value == null ? '' : params.value) }];
      return [];
    }
    function addQuery(params) {
      pm.request.url = withQuery(pm.request.url, queryPairs(splitUrl(pm.request.url).query).concat(toPairs(params)));
    }
    function removeQuery(names) {
      var drop = (Array.isArray(names) ? names : [names]).map(function (n) { return String(n && n.key != null ? n.key : n); });
      pm.request.url = withQuery(pm.request.url, queryPairs(splitUrl(pm.request.url).query).filter(function (p) { return drop.indexOf(p.key) < 0; }));
    }

    function stringHelper(name, descriptor) {
      descriptor.configurable = true;
      descriptor.enumerable = false;
      Object.defineProperty(String.prototype, name, descriptor);
    }
    stringHelper('getPath', { value: function () { return splitUrl(this).path; } });
    stringHelper('getHost', { value: function () { return splitUrl(this).host; } });
    stringHelper('getQueryString', { value: function () { return splitUrl(this).query; } });
    stringHelper('getPathWithQuery', { value: function () { var u = splitUrl(this); return u.path + (u.query ? '?' + u.query : ''); } });
    stringHelper('query', {
      get: function () {
        var self = String(this);
        var pairs = queryPairs(splitUrl(self).query);
        function find(name) { for (var i = 0; i < pairs.length; i++) if (pairs[i].key === String(name)) return pairs[i]; }
        return {
          get: function (name) { var p = find(name); return p ? p.value : undefined; },
          has: function (name) { return !!find(name); },
          toObject: function () { var out = {}; pairs.forEach(function (p) { out[p.key] = p.value; }); return out; },
          all: function () { return pairs.slice(); },
          each: function (fn) { pairs.forEach(function (p) { fn(p); }); },
          count: function () { return pairs.length; },
          add: function (params) { if (isRequestUrl(self)) addQuery(params); },
          remove: function (names) { if (isRequestUrl(self)) removeQuery(names); },
        };
      },
    });
    function replaceBody(current, next) {
      if (pm.request.body == null || String(current) !== String(pm.request.body)) return;
      pm.request.body = (next && typeof next === 'object') ? String(next.raw == null ? '' : next.raw) : String(next);
    }
    stringHelper('raw', {
      get: function () { return String(this); },
      set: function (next) { replaceBody(this, next); },
    });
    stringHelper('update', { value: function (next) { replaceBody(this, next); } });

    pm.request = {
      method: rq.method,
      url: rq.url,
      body: rq.body,
      headers: requestHeaders.api,
      addHeader: requestHeaders.api.add,
      upsertHeader: requestHeaders.api.upsert,
      removeHeader: requestHeaders.api.remove,
      addQueryParams: addQuery,
      removeQueryParams: removeQuery,
    };
  })();

  function requestSnapshot() {
    var body = pm.request.body;
    if (body != null && typeof body === 'object') body = body.raw == null ? JSON.stringify(body) : body.raw;
    return {
      method: String(pm.request.method),
      url: String(pm.request.url),
      headers: requestHeaders.list.map(function (h) { return [String(h.key), String(h.value), requestHeaders.untouchedIndex(h)]; }),
      body: body == null ? null : String(body),
    };
  }
  var initialRequest = requestSnapshot();

  // ---- pm.response ---------------------------------------------------------
  if (typeof __pm_response !== "undefined") {
    var rs = __pm_response;
    var responseHeaderStore = headerStore(rs.__header_list);
    var rheaders = {
      get: responseHeaderStore.api.get,
      has: responseHeaderStore.api.has,
      toObject: responseHeaderStore.api.toObject,
      each: responseHeaderStore.api.each,
      all: responseHeaderStore.api.all,
      count: responseHeaderStore.api.count,
    };
    var bodySize = utf8Bytes(rs.text).length;
    pm.response = {
      code: rs.code,
      status: rs.status,
      responseTime: rs.responseTime,
      responseSize: bodySize,
      headers: rheaders,
      text: function () { return rs.text; },
      json: function () { return JSON.parse(rs.text); },
      reason: function () { return rs.status; },
      size: function () { return { body: bodySize, header: 0, total: bodySize }; },
    };
    // pm.response.to: getter returns a fresh chai assertion on pm.response,
    // enabling pm.response.to.have.status(n) via the registered chai plugin.
    Object.defineProperty(pm.response, 'to', {
      get: function () { return pm.expect(pm.response); },
    });
  }

  // ---- pm.<scope> : environment / globals / collectionVariables / variables -
  var typedVars = (typeof __pm_typed !== "undefined") ? __pm_typed : {};
  function isTyped(k) { return Object.prototype.hasOwnProperty.call(typedVars, k); }

  function replaceVariables(template) {
    if (typeof template !== "string" || typeof __pm_vars === "undefined") return template;
    return template.replace(/\{\{\s*([^{}]+?)\s*\}\}/g, function (whole, name) {
      if (__pm_vars[name] !== undefined) return __pm_vars[name];
      if (name.charAt(0) === '$') {
        var generated = __pm_dynamic(name.slice(1));
        if (generated != null) return generated;
      }
      return whole;
    });
  }

  function makeScope(scopeName) {
    return {
      get: function (k) {
        if (isTyped(k)) return typedVars[k];
        return (typeof __pm_vars !== "undefined") ? __pm_vars[k] : undefined;
      },
      has: function (k) {
        return (typeof __pm_vars !== "undefined") && (__pm_vars[k] !== undefined);
      },
      set: function (k, v) {
        k = String(k);
        // Numbers and booleans read back as text, as they always have; only objects and arrays keep their type.
        var json = null;
        if (v !== null && typeof v === 'object') {
          try { json = JSON.stringify(v); } catch (e) { json = null; }
          if (json === undefined) json = null;
        }
        if (json === null) delete typedVars[k]; else typedVars[k] = v;
        if (typeof __pm_vars !== "undefined") __pm_vars[k] = String(v);
        __pm_mutate("set", scopeName, k, String(v), json);
      },
      unset: function (k) {
        delete typedVars[k];
        if (typeof __pm_vars !== "undefined") delete __pm_vars[k];
        __pm_mutate("unset", scopeName, String(k), null, null);
      },
      replaceIn: replaceVariables,
      toObject: function () {
        var out = {};
        if (typeof __pm_vars !== "undefined") {
          for (var k in __pm_vars) out[k] = isTyped(k) ? typedVars[k] : __pm_vars[k];
        }
        return out;
      },
    };
  }
  pm.environment = makeScope("environment");
  pm.globals = makeScope("globals");
  pm.collectionVariables = makeScope("collection");
  pm.variables = makeScope("variables");

  // ---- pm.info + pm.iterationData ------------------------------------------
  pm.info = (typeof __pm_info !== "undefined") ? __pm_info : {};
  (function () {
    var d = (typeof __pm_data !== "undefined") ? __pm_data : {};
    pm.iterationData = {
      get: function (k) { return d[k]; },
      has: function (k) { return Object.prototype.hasOwnProperty.call(d, k); },
      toObject: function () { return d; },
    };
  })();

  // ---- pm.execution.setNextRequest + legacy postman.* ----------------------
  function _setNext(name) { __pm_set_next(name == null ? null : String(name)); }
  var location = (typeof __pm_location !== "undefined") ? __pm_location.slice() : [];
  location.current = location.length ? location[location.length - 1] : pm.info.requestName;
  pm.execution = {
    setNextRequest: _setNext,
    skipRequest: function () { __pm_skip(); },
    location: location,
  };
  pm.visualizer = { set: function () {}, clear: function () {} };
  globalThis.postman = {
    setNextRequest: _setNext,
    setEnvironmentVariable: function (k, v) { pm.environment.set(k, v); },
    getEnvironmentVariable: function (k) { return pm.environment.get(k); },
    clearEnvironmentVariable: function (k) { pm.environment.unset(k); },
    setGlobalVariable: function (k, v) { pm.globals.set(k, v); },
    getGlobalVariable: function (k) { return pm.globals.get(k); },
    clearGlobalVariable: function (k) { pm.globals.unset(k); },
    getResponseHeader: function (name) {
      return (typeof __pm_response !== "undefined") ? pm.response.headers.get(name) : undefined;
    },
  };

  // ---- legacy globals: tests[...], responseBody, responseCode, ... ----------
  // Configurable, so a script that declares its own `const data` still runs.
  var legacyTests = {};
  defineGlobal('tests', legacyTests);
  function defineLegacyGlobal(name, build) {
    defineLazyGlobal(name, function () {
      var value = build();
      defineGlobal(name, value);
      return value;
    });
  }
  defineLegacyGlobal('environment', function () { return pm.environment.toObject(); });
  defineLegacyGlobal('globals', function () { return pm.globals.toObject(); });
  defineGlobal('iteration', pm.info.iteration);
  defineLegacyGlobal('data', function () { return pm.iterationData.toObject(); });
  defineLegacyGlobal('request', function () {
    return {
      method: pm.request.method,
      url: pm.request.url,
      headers: pm.request.headers.toObject(),
      data: pm.request.body,
      name: pm.info.requestName,
    };
  });
  if (typeof __pm_response !== "undefined") {
    defineGlobal('responseBody', __pm_response.text);
    defineGlobal('responseTime', __pm_response.responseTime);
    defineLegacyGlobal('responseCode', function () {
      return { code: __pm_response.code, name: __pm_response.status, detail: '' };
    });
    defineLegacyGlobal('responseHeaders', function () { return pm.response.headers.toObject(); });
  }

  function flushLegacyTests() {
    var recorded = globalThis.tests;
    if (!recorded || typeof recorded !== 'object') return;
    Object.keys(recorded).forEach(function (name) {
      var passed = !!recorded[name];
      __pm_record(String(name), passed, passed ? null : 'expected false to be truthy', false);
    });
  }

  // ---- timers: queued here, fired by the host once the script body returns --
  var timers = [];
  var timerSequence = 0;
  function addTimer(fn, ms, repeat, args) {
    if (typeof fn !== 'function') return 0;
    var delay = Number(ms) > 0 ? Number(ms) : 0;
    var id = ++timerSequence;
    timers.push({ id: id, due: Date.now() + delay, fn: fn, args: args, every: repeat ? Math.max(delay, 1) : 0 });
    return id;
  }
  function nextTimer() {
    var next = null;
    for (var i = 0; i < timers.length; i++) {
      if (!next || timers[i].due < next.due || (timers[i].due === next.due && timers[i].id < next.id)) next = timers[i];
    }
    return next;
  }
  function clearTimer(id) { timers = timers.filter(function (t) { return t.id !== id; }); }
  defineGlobal('setTimeout', function (fn, ms) { return addTimer(fn, ms, false, Array.prototype.slice.call(arguments, 2)); });
  defineGlobal('setInterval', function (fn, ms) { return addTimer(fn, ms, true, Array.prototype.slice.call(arguments, 2)); });
  defineGlobal('setImmediate', function (fn) { return addTimer(fn, 0, false, Array.prototype.slice.call(arguments, 1)); });
  defineGlobal('clearTimeout', clearTimer);
  defineGlobal('clearInterval', clearTimer);
  defineGlobal('clearImmediate', clearTimer);
  globalThis.__pm_timer_delay = function () {
    var next = nextTimer();
    return next ? Math.max(0, next.due - Date.now()) : -1;
  };
  globalThis.__pm_timer_fire = function () {
    var next = nextTimer();
    if (!next) return;
    if (next.every) next.due = Date.now() + next.every; else clearTimer(next.id);
    next.fn.apply(null, next.args);
  };

  globalThis.__pm_finish = function () {
    flushLegacyTests();
    if (typeof __pm_response !== "undefined") return '{"patch":null}';
    var now = requestSnapshot();
    var patch = {};
    var changed = false;
    ['method', 'url', 'headers', 'body'].forEach(function (field) {
      if (JSON.stringify(now[field]) !== JSON.stringify(initialRequest[field])) {
        patch[field] = now[field];
        changed = true;
      }
    });
    return JSON.stringify({ patch: changed ? patch : null });
  };

  // ---- pm.cookies: the session's cookies for this URL plus this response's --
  (function () {
    var jar = {};
    if (typeof __pm_cookies !== "undefined") {
      for (var held in __pm_cookies) jar[held] = __pm_cookies[held];
    }
    if (typeof __pm_response !== "undefined" && __pm_response.__headers) {
      var sc = __pm_response.__headers["set-cookie"];
      if (sc) {
        String(sc).split(",").forEach(function (part) {
          var nameVal = part.split(";")[0];
          var eq = nameVal.indexOf("=");
          if (eq > 0) jar[nameVal.slice(0, eq).trim()] = nameVal.slice(eq + 1).trim();
        });
      }
    }
    pm.cookies = {
      has: function (name) { return Object.prototype.hasOwnProperty.call(jar, name); },
      get: function (name) { return jar[name]; },
      toObject: function () { var out = {}; for (var name in jar) out[name] = jar[name]; return out; },
    };
  })();

  // ---- pm.sendRequest(reqOrUrl, callback): synchronous bridge --------------
  // The native bridge takes a string body only: returns [bodyString, contentType|null].
  function flattenBody(body) {
    if (body === null || body === undefined || typeof body === "string") return [body, null];
    if (typeof body !== "object") return [String(body), null];
    if (body.mode === "urlencoded") {
      var pairs = [];
      var list = body.urlencoded || [];
      for (var i = 0; i < list.length; i++) {
        var p = list[i];
        if (!p || p.disabled || !p.key) continue;
        pairs.push(encodeURIComponent(p.key) + "=" + encodeURIComponent(p.value == null ? "" : p.value));
      }
      return [pairs.join("&"), "application/x-www-form-urlencoded"];
    }
    var raw = body.raw;
    if (raw === null || raw === undefined) return [undefined, null];
    return [typeof raw === "string" ? raw : JSON.stringify(raw), null];
  }

  function hasHeader(headers, name) {
    if (!headers) return false;
    var want = name.toLowerCase();
    if (Array.isArray(headers)) {
      for (var i = 0; i < headers.length; i++) {
        if (headers[i] && String(headers[i].key).toLowerCase() === want) return true;
      }
      return false;
    }
    for (var k in headers) {
      if (k.toLowerCase() === want) return true;
    }
    return false;
  }

  pm.sendRequest = function (spec, cb) {
    if (spec && typeof spec === "object" && spec.body && typeof spec.body === "object") {
      var flat = flattenBody(spec.body);
      var headers = spec.header || spec.headers;
      if (flat[1] && !hasHeader(headers, "content-type")) {
        if (Array.isArray(headers)) {
          headers = headers.concat([{ key: "Content-Type", value: flat[1] }]);
        } else {
          var merged = { "Content-Type": flat[1] };
          for (var hk in headers || {}) merged[hk] = headers[hk];
          headers = merged;
        }
      }
      spec = { url: spec.url, method: spec.method, header: headers, body: flat[0] };
    }
    // __pm_send returns a JSON string: { code, text, ... } or { __error }
    var raw = JSON.parse(__pm_send(spec));
    if (raw && raw.__error) {
      var failure = new Error(String(raw.__error));
      if (typeof cb === 'function') { cb(failure, null); return; }
      return Promise.reject(failure);
    }
    var nested = headerStore(raw.headers).api;
    var res = {
      code: raw.code,
      status: raw.status,
      responseTime: raw.responseTime,
      responseSize: utf8Bytes(raw.text).length,
      headers: { get: nested.get, has: nested.has, toObject: nested.toObject, each: nested.each, all: nested.all },
      text: function () { return raw.text; },
      json: function () { return JSON.parse(raw.text); },
    };
    Object.defineProperty(res, 'to', { get: function () { return pm.expect(res); } });
    if (typeof cb === 'function') { cb(null, res); return; }
    return Promise.resolve(res);
  };

  // ---- Buffer (utf8 / base64 / hex / latin1) --------------------------------
  function GoldenBuffer(bytes) {
    this.bytes = bytes;
    this.length = bytes.length;
  }
  GoldenBuffer.prototype.toString = function (encoding) {
    var bytes = this.bytes;
    switch (String(encoding || 'utf8').toLowerCase()) {
      case 'base64': return btoa(String.fromCharCode.apply(null, bytes));
      case 'hex': return bytes.map(function (b) { return (b < 16 ? '0' : '') + b.toString(16); }).join('');
      case 'latin1':
      case 'binary': return String.fromCharCode.apply(null, bytes);
      default: return utf8Text(bytes);
    }
  };
  GoldenBuffer.prototype.toJSON = function () { return { type: 'Buffer', data: this.bytes.slice() }; };
  var BufferShim = {
    from: function (input, encoding) {
      if (input instanceof GoldenBuffer) return new GoldenBuffer(input.bytes.slice());
      if (Array.isArray(input)) return new GoldenBuffer(input.map(function (b) { return b & 255; }));
      var text = String(input);
      switch (String(encoding || 'utf8').toLowerCase()) {
        case 'base64': return new GoldenBuffer(atob(text).split('').map(function (c) { return c.charCodeAt(0); }));
        case 'hex': return new GoldenBuffer((text.match(/../g) || []).map(function (pair) { return parseInt(pair, 16); }));
        case 'latin1':
        case 'binary': return new GoldenBuffer(text.split('').map(function (c) { return c.charCodeAt(0) & 255; }));
        default: return new GoldenBuffer(utf8Bytes(text));
      }
    },
    byteLength: function (text) { return utf8Bytes(String(text)).length; },
    isBuffer: function (value) { return value instanceof GoldenBuffer; },
    concat: function (buffers) {
      return new GoldenBuffer(buffers.reduce(function (all, b) { return all.concat(b.bytes); }, []));
    },
  };
  defineGlobal('Buffer', BufferShim);

  // ---- schema validators backed by the built-in draft-07 subset --------------
  var tv4Shim = {
    error: null,
    validate: function (data, schema) {
      var errors = validateSchema(schema, data, '$', schema);
      tv4Shim.error = errors.length ? { message: errors[0] } : null;
      return errors.length === 0;
    },
    validateResult: function (data, schema) {
      var errors = validateSchema(schema, data, '$', schema);
      return { valid: errors.length === 0, error: errors.length ? { message: errors[0] } : null };
    },
    validateMultiple: function (data, schema) {
      var errors = validateSchema(schema, data, '$', schema);
      return { valid: errors.length === 0, errors: errors.map(function (m) { return { message: m }; }) };
    },
  };
  function AjvShim() { this.errors = null; }
  AjvShim.prototype.compile = function (schema) {
    var validate = function (data) {
      var errors = validateSchema(schema, data, '$', schema);
      validate.errors = errors.length ? errors.map(function (m) { return { message: m }; }) : null;
      return errors.length === 0;
    };
    validate.errors = null;
    return validate;
  };
  AjvShim.prototype.validate = function (schema, data) {
    var validate = this.compile(schema);
    var valid = validate(data);
    this.errors = validate.errors;
    return valid;
  };
  AjvShim.prototype.errorsText = function (errors) {
    return (errors || this.errors || []).map(function (e) { return e.message; }).join(', ');
  };

  require.define('chai', function () { return chai; });
  require.define('atob', function () { return atob; });
  require.define('btoa', function () { return btoa; });
  require.define('buffer', function () { return { Buffer: BufferShim }; });
  require.define('tv4', function () { return tv4Shim; });
  require.define('ajv', function () { return AjvShim; });
  delete require.define;
  defineGlobal('tv4', tv4Shim);
  defineLazyGlobal('_', function () { return require('lodash'); });
  defineLazyGlobal('CryptoJS', function () { return require('crypto-js'); });
})();
