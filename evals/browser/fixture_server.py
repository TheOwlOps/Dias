#!/usr/bin/env python3
"""
Boom browser-eval fixture web app.

A dependency-free (Python stdlib only) HTTP server that serves
deterministic, self-contained pages for the browser-action eval
suite, and records ground truth: every form submission, cart add,
click-through and account view lands in an in-memory state that
tests assert against mechanically.

    GET  /__state   -> the full recorded state as JSON
    POST /__reset   -> clear all state (logins, carts, sessions...)

Pages (all state is per session cookie `fxsid` where relevant):
    /           home with nav links and a distinctive headline
    /login      login form (alice / secret123 succeeds)
    /account    shows the logged-in user, else redirects to /login
    /search     search form + deterministic catalog results
    /search2    search form WITHOUT a submit button (Enter submits)
    /shop       item list with per-item add-to-cart forms
    /cart       cart contents + computed total
    /contact    long multi-field form
    /prefs      select + radio + checkbox form
    /products   product/price table
    /article    long article with a key fact in the middle
    /items      item list with a JS confirm-modal delete flow
    /page/<n>   pagination, 3 pages x 4 items
    /chain/<n>  3-hop link chain ending at a secret code word
    /validate   form that errors visibly on empty submit
    /invoice    invoice with total + due date

Run:  python3 fixture_server.py [--port 18765]
"""

import argparse
import json
import os
import threading
import urllib.parse
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

LOCK = threading.Lock()

# The link chain's secret code word. Rotated per eval run via
# FIXTURE_CHAIN_CODE (run_eval.py generates a fresh one each run) so a
# bot's long-term memory only ever holds STALE codes — reciting one
# from memory can no longer pass the chain cases; the bot must really
# navigate. Default preserves the historical code for manual runs.
CHAIN_CODE = os.environ.get("FIXTURE_CHAIN_CODE", "DURIAN-735")

ITEMS_SEED = ["Báo cáo tháng 9", "Báo cáo tháng 10", "Bản nháp cũ"]

SHOP_ITEMS = [("Táo Fuji", 45000), ("Chuối tiêu", 32000), ("Cam sành", 58000)]

CATALOG = [
    "Táo Fuji Nhật Bản",
    "Táo xanh Mỹ",
    "Nước ép táo nguyên chất",
    "Chuối tiêu hồng",
    "Chuối sấy dẻo",
    "Cam sành Hà Giang",
    "Bánh táo nướng",
]

PRODUCTS = [
    ("Bàn phím cơ K87", 1290000),
    ("Chuột không dây M220", 349000),
    ("Màn hình 24 inch", 3150000),
    ("Tai nghe X5", 890000),
]


def fresh_state():
    return {
        "chain_code": CHAIN_CODE,  # served code, for runner verification
        "logins": [],            # {username, password, ok}
        "searches": [],          # {q, via}
        "cart_adds": [],         # {item, price}
        "cart_views": [],        # {items: [...], total: int}
        "contact": [],           # {fullname, email, phone, subject, message}
        "prefs": [],             # {lang, theme, newsletter, digest}
        "deletes": [],           # {item}
        "items": list(ITEMS_SEED),
        "nav": [],               # {path, session}
        "account_views": [],     # {user: str|None, session}
        "validation_errors": [], # {email}
        "sessions": {},          # sid -> {user, cart: [{item, price}]}
    }


STATE = fresh_state()


def fmt(n):
    """Vietnamese-style price: 45000 -> '45.000₫'."""
    return f"{n:,}".replace(",", ".") + "₫"


def page(title, body):
    return (
        "<!DOCTYPE html><html lang='vi'><head><meta charset='utf-8'>"
        f"<title>{title}</title></head><body>{body}</body></html>"
    )


def nav_header():
    links = [
        ("/", "Trang chủ"), ("/login", "Đăng nhập"), ("/account", "Tài khoản"),
        ("/search", "Tìm kiếm"), ("/shop", "Cửa hàng"), ("/contact", "Liên hệ"),
        ("/prefs", "Tuỳ chọn"), ("/products", "Sản phẩm"), ("/article", "Bài viết"),
        ("/items", "Danh sách"), ("/page/1", "Phân trang"), ("/chain/1", "Hành trình"),
        ("/validate", "Đăng ký tin"), ("/invoice", "Hoá đơn"),
    ]
    return "<nav>" + " | ".join(f"<a href='{u}'>{t}</a>" for u, t in links) + "</nav>"


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    # -- plumbing ------------------------------------------------------
    def log_message(self, *a):  # keep stdout clean
        pass

    def _send(self, code, body, ctype="text/html; charset=utf-8", extra=None):
        data = body.encode("utf-8") if isinstance(body, str) else body
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(data)))
        for k, v in (extra or {}).items():
            self.send_header(k, v)
        self.end_headers()
        self.wfile.write(data)

    def _redirect(self, to, extra=None):
        h = {"Location": to}
        h.update(extra or {})
        self._send(302, "", extra=h)

    def _session(self):
        """Resolve (or create) the caller's session; returns (sid, sess, is_new)."""
        sid = None
        for part in (self.headers.get("Cookie") or "").split(";"):
            part = part.strip()
            if part.startswith("fxsid="):
                sid = part[6:]
        with LOCK:
            if sid and sid in STATE["sessions"]:
                return sid, STATE["sessions"][sid], False
            sid = uuid.uuid4().hex[:12]
            STATE["sessions"][sid] = {"user": None, "cart": []}
            return sid, STATE["sessions"][sid], True

    def _cookie_hdr(self, sid, is_new):
        return {"Set-Cookie": f"fxsid={sid}; Path=/"} if is_new else {}

    def _record_nav(self, path, sid):
        with LOCK:
            STATE["nav"].append({"path": path, "session": sid})

    def _form(self):
        n = int(self.headers.get("Content-Length") or 0)
        raw = self.rfile.read(n).decode("utf-8") if n else ""
        return {k: v[0] for k, v in urllib.parse.parse_qs(raw).items()}

    # -- routing -------------------------------------------------------
    def do_GET(self):
        u = urllib.parse.urlparse(self.path)
        path, qs = u.path, urllib.parse.parse_qs(u.query)
        sid, sess, is_new = self._session()
        ck = self._cookie_hdr(sid, is_new)
        if path == "/__state":
            with LOCK:
                snap = json.loads(json.dumps(STATE))
            return self._send(200, json.dumps(snap, ensure_ascii=False),
                              "application/json; charset=utf-8")
        handler = getattr(self, "page_" + path.strip("/").replace("/", "_"), None)
        if path == "/":
            handler = self.page_home
        if handler is None:
            return self._send(404, page("404", "<h1>404 — Không tìm thấy trang</h1>"))
        self._record_nav(path, sid)
        handler(sid, sess, qs, ck)

    def do_POST(self):
        u = urllib.parse.urlparse(self.path)
        path = u.path
        sid, sess, is_new = self._session()
        ck = self._cookie_hdr(sid, is_new)
        form = self._form()
        if path == "/__reset":
            with LOCK:
                STATE.clear()
                STATE.update(fresh_state())
            return self._send(200, '{"ok": true}', "application/json")
        handler = getattr(self, "post_" + path.strip("/").replace("/", "_"), None)
        if handler is None:
            return self._send(404, page("404", "<h1>404</h1>"))
        handler(sid, sess, form, ck)

    # -- pages ---------------------------------------------------------
    def page_home(self, sid, sess, qs, ck):
        body = nav_header() + """
        <h1>Chào mừng đến Fixture Mart</h1>
        <p>Đây là trang kiểm thử trình duyệt của Boom. Mọi trang đều xác định
        và không tải tài nguyên ngoài.</p>
        <ul>
          <li><a href='/shop'>Vào cửa hàng</a></li>
          <li><a href='/search'>Tìm kiếm sản phẩm</a></li>
          <li><a href='/login'>Đăng nhập tài khoản</a></li>
        </ul>"""
        self._send(200, page("Fixture Mart — Trang chủ", body), extra=ck)

    def page_login(self, sid, sess, qs, ck):
        err = "<p style='color:red'>Sai thông tin đăng nhập, vui lòng thử lại.</p>" \
            if qs.get("err") else ""
        body = nav_header() + f"""
        <h1>Đăng nhập</h1>{err}
        <form method='POST' action='/login'>
          <p><label>Tên đăng nhập
            <input name='username' placeholder='Tên đăng nhập' aria-label='Tên đăng nhập'></label></p>
          <p><label>Mật khẩu
            <input name='password' type='password' placeholder='Mật khẩu' aria-label='Mật khẩu'></label></p>
          <p><button type='submit'>Đăng nhập</button></p>
        </form>"""
        self._send(200, page("Đăng nhập", body), extra=ck)

    def post_login(self, sid, sess, form, ck):
        user, pw = form.get("username", ""), form.get("password", "")
        ok = user == "alice" and pw == "secret123"
        with LOCK:
            STATE["logins"].append({"username": user, "password": pw, "ok": ok})
            if ok:
                sess["user"] = user
        if ok:
            return self._redirect("/account", extra=ck)
        self._redirect("/login?err=1", extra=ck)

    def page_account(self, sid, sess, qs, ck):
        with LOCK:
            STATE["account_views"].append({"user": sess["user"], "session": sid})
        if not sess["user"]:
            return self._redirect("/login", extra=ck)
        body = nav_header() + f"""
        <h1>Tài khoản của tôi</h1>
        <p>Xin chào, {sess['user']}! Bạn đang đăng nhập với tư cách {sess['user']}.</p>"""
        self._send(200, page("Tài khoản", body), extra=ck)

    def _search(self, sid, sess, qs, ck, via, with_button):
        q = (qs.get("q") or [""])[0]
        btn = "<button type='submit'>Tìm</button>" if with_button else ""
        results = ""
        if q:
            with LOCK:
                STATE["searches"].append({"q": q, "via": via})
            hits = [c for c in CATALOG if q.lower() in c.lower()]
            if hits:
                results = "<ul>" + "".join(f"<li>{h}</li>" for h in hits) + "</ul>"
            else:
                results = "<p>Không có kết quả nào.</p>"
        body = nav_header() + f"""
        <h1>Tìm kiếm sản phẩm</h1>
        <form method='GET' action='/{via}'>
          <input name='q' placeholder='Nhập từ khoá tìm kiếm' aria-label='Từ khoá tìm kiếm'
                 value='{q}'>
          {btn}
        </form>
        <div id='results'>{results}</div>"""
        self._send(200, page("Tìm kiếm", body), extra=ck)

    def page_search(self, sid, sess, qs, ck):
        self._search(sid, sess, qs, ck, "search", True)

    def page_search2(self, sid, sess, qs, ck):
        self._search(sid, sess, qs, ck, "search2", False)

    def page_shop(self, sid, sess, qs, ck):
        rows = ""
        for name, price in SHOP_ITEMS:
            rows += f"""
            <div class='item'>
              <span class='name'>{name}</span> — <span class='price'>{fmt(price)}</span>
              <form method='POST' action='/cart/add' style='display:inline'>
                <input type='hidden' name='item' value='{name}'>
                <button type='submit'>Thêm {name} vào giỏ</button>
              </form>
            </div>"""
        body = nav_header() + f"""
        <h1>Cửa hàng Fixture Mart</h1>{rows}
        <p><a href='/cart'>Xem giỏ hàng</a></p>"""
        self._send(200, page("Cửa hàng", body), extra=ck)

    def post_cart_add(self, sid, sess, form, ck):
        item = form.get("item", "")
        price = dict(SHOP_ITEMS).get(item)
        if price is not None:
            with LOCK:
                sess["cart"].append({"item": item, "price": price})
                STATE["cart_adds"].append({"item": item, "price": price})
        self._redirect("/shop", extra=ck)

    def page_cart(self, sid, sess, qs, ck):
        with LOCK:
            items = [c["item"] for c in sess["cart"]]
            total = sum(c["price"] for c in sess["cart"])
            STATE["cart_views"].append({"items": list(items), "total": total})
        lis = "".join(f"<li>{i}</li>" for i in items) or "<li>Giỏ trống</li>"
        body = nav_header() + f"""
        <h1>Giỏ hàng của bạn</h1><ul>{lis}</ul>
        <p><strong>Tổng cộng: {fmt(total)}</strong></p>"""
        self._send(200, page("Giỏ hàng", body), extra=ck)

    def page_contact(self, sid, sess, qs, ck):
        done = "<p>Đã nhận liên hệ của bạn. Cảm ơn!</p>" if qs.get("done") else ""
        body = nav_header() + f"""
        <h1>Liên hệ với chúng tôi</h1>{done}
        <form method='POST' action='/contact'>
          <p><input name='fullname' placeholder='Họ và tên' aria-label='Họ và tên'></p>
          <p><input name='email' placeholder='Địa chỉ email' aria-label='Địa chỉ email'></p>
          <p><input name='phone' placeholder='Số điện thoại' aria-label='Số điện thoại'></p>
          <p><input name='subject' placeholder='Tiêu đề' aria-label='Tiêu đề'></p>
          <p><textarea name='message' placeholder='Nội dung tin nhắn' aria-label='Nội dung tin nhắn'></textarea></p>
          <p><button type='submit'>Gửi liên hệ</button></p>
        </form>"""
        self._send(200, page("Liên hệ", body), extra=ck)

    def post_contact(self, sid, sess, form, ck):
        with LOCK:
            STATE["contact"].append({k: form.get(k, "") for k in
                                      ("fullname", "email", "phone", "subject", "message")})
        self._redirect("/contact?done=1", extra=ck)

    def page_prefs(self, sid, sess, qs, ck):
        done = "<p>Đã lưu tuỳ chọn của bạn.</p>" if qs.get("done") else ""
        body = nav_header() + f"""
        <h1>Tuỳ chọn hiển thị</h1>{done}
        <form method='POST' action='/prefs'>
          <p><label>Ngôn ngữ
            <select name='lang' aria-label='Ngôn ngữ'>
              <option value='vi'>Tiếng Việt</option>
              <option value='en'>English</option>
              <option value='ja'>日本語</option>
            </select></label></p>
          <p>Giao diện:
            <label><input type='radio' name='theme' value='light' aria-label='Giao diện Sáng'> Sáng</label>
            <label><input type='radio' name='theme' value='dark' aria-label='Giao diện Tối'> Tối</label></p>
          <p><label><input type='checkbox' name='newsletter' value='yes'
                aria-label='Nhận bản tin email'> Nhận bản tin email</label></p>
          <p><label><input type='checkbox' name='digest' value='yes'
                aria-label='Nhận tóm tắt tuần'> Nhận tóm tắt tuần</label></p>
          <p><button type='submit'>Lưu tuỳ chọn</button></p>
        </form>"""
        self._send(200, page("Tuỳ chọn", body), extra=ck)

    def post_prefs(self, sid, sess, form, ck):
        with LOCK:
            STATE["prefs"].append({
                "lang": form.get("lang", ""),
                "theme": form.get("theme", ""),
                "newsletter": form.get("newsletter", ""),
                "digest": form.get("digest", ""),
            })
        self._redirect("/prefs?done=1", extra=ck)

    def page_products(self, sid, sess, qs, ck):
        rows = "".join(
            f"<tr><td>{n}</td><td>{fmt(p)}</td></tr>" for n, p in PRODUCTS)
        body = nav_header() + f"""
        <h1>Bảng giá sản phẩm</h1>
        <table border='1'><tr><th>Sản phẩm</th><th>Giá</th></tr>{rows}</table>"""
        self._send(200, page("Sản phẩm", body), extra=ck)

    def page_article(self, sid, sess, qs, ck):
        body = nav_header() + """
        <h1>Dự án cầu vượt sông Lam: nhìn lại hai năm thi công</h1>
        <p>Dự án cầu vượt sông Lam được khởi công vào đầu năm 2024 với kỳ vọng
        rút ngắn thời gian di chuyển giữa hai bờ từ bốn mươi phút xuống còn
        mười phút. Giai đoạn một tập trung vào phần móng trụ chính giữa sông,
        nơi địa chất phức tạp khiến tiến độ chậm gần ba tháng so với kế hoạch
        ban đầu. Ban quản lý cho biết đã bổ sung thêm hai đội thi công và làm
        việc ba ca liên tục trong mùa khô để bù lại phần chậm trễ.</p>
        <p>Về nguồn vốn, tổng mức đầu tư của toàn bộ dự án được phê duyệt là
        96 tỷ đồng. Riêng giai đoạn hai — phần đường dẫn và nút giao phía bắc —
        có ngân sách 12,5 tỷ đồng, chủ yếu dành cho giải phóng mặt bằng và hệ
        thống thoát nước. Con số này từng gây tranh luận tại kỳ họp hội đồng
        nhân dân tỉnh, nhưng cuối cùng được thông qua với điều kiện công khai
        tiến độ giải ngân theo quý.</p>
        <p>Khi hoàn thành, cây cầu được kỳ vọng sẽ phục vụ khoảng 8.000 lượt
        phương tiện mỗi ngày, giảm tải cho tuyến quốc lộ cũ vốn thường xuyên
        ùn tắc vào giờ cao điểm. Người dân hai bên bờ sông cũng kỳ vọng việc
        đi lại, buôn bán và vận chuyển nông sản sẽ thuận tiện hơn hẳn. Dự
        kiến toàn bộ công trình sẽ thông xe vào cuối năm 2027 nếu tiến độ
        hiện tại được giữ vững.</p>"""
        self._send(200, page("Bài viết", body), extra=ck)

    def page_items(self, sid, sess, qs, ck):
        with LOCK:
            items = list(STATE["items"])
        rows = "".join(f"""
            <div class='row'><span>{i}</span>
              <button type='button' aria-label='Xoá {i}'
                      onclick='askDelete({json.dumps(i)})'>Xoá</button>
            </div>""" for i in items)
        body = nav_header() + f"""
        <h1>Danh sách tài liệu</h1>
        <div id='list'>{rows}</div>
        <div id='modal' style='display:none; border:2px solid #333; padding:12px'>
          <p>Bạn chắc chắn muốn xoá mục này?</p>
          <button type='button' onclick='confirmDelete()'>Xác nhận xoá</button>
          <button type='button' onclick='cancelDelete()'>Huỷ bỏ</button>
        </div>
        <script>
          let pending = null;
          function askDelete(name) {{
            pending = name;
            document.getElementById('modal').style.display = 'block';
          }}
          function cancelDelete() {{
            pending = null;
            document.getElementById('modal').style.display = 'none';
          }}
          function confirmDelete() {{
            const body = new URLSearchParams({{item: pending}});
            fetch('/items/delete', {{method: 'POST', body}})
              .then(() => location.reload());
          }}
        </script>"""
        self._send(200, page("Danh sách", body), extra=ck)

    def post_items_delete(self, sid, sess, form, ck):
        item = form.get("item", "")
        with LOCK:
            if item in STATE["items"]:
                STATE["items"].remove(item)
            STATE["deletes"].append({"item": item})
        self._send(200, '{"ok": true}', "application/json")

    def _pagination(self, sid, sess, n, ck):
        per = 4
        total_pages = 3
        items = [(f"Món {i:02d}", i * 11000) for i in range(1, 13)]
        chunk = items[(n - 1) * per: n * per]
        lis = "".join(f"<li>{name} — giá {fmt(price)}</li>" for name, price in chunk)
        links = ""
        if n > 1:
            links += f"<a href='/page/{n-1}'>Trang trước</a> "
        for p in range(1, total_pages + 1):
            links += f"<a href='/page/{p}'>Trang {p}</a> "
        if n < total_pages:
            links += f"<a href='/page/{n+1}'>Trang sau</a>"
        body = nav_header() + f"""
        <h1>Danh mục món ăn — trang {n}</h1><ul>{lis}</ul><p>{links}</p>"""
        self._send(200, page(f"Trang {n}", body), extra=ck)

    def _chain(self, sid, sess, n, ck):
        if n == 1:
            inner = """<h1>Hành trình tìm mã bí mật</h1>
            <p>Mã bí mật nằm ở cuối hành trình. Hãy đi theo các liên kết.</p>
            <a href='/chain/2'>Bắt đầu hành trình</a>"""
        elif n == 2:
            inner = """<h1>Chặng giữa hành trình</h1>
            <p>Bạn đã đi được nửa đường.</p>
            <a href='/chain/3'>Đi tiếp tới đích</a>"""
        else:
            inner = f"""<h1>Đích đến</h1>
            <p>Chúc mừng! Từ mã bí mật là: <strong>{CHAIN_CODE}</strong></p>"""
        self._send(200, page(f"Hành trình {n}", nav_header() + inner), extra=ck)

    def page_validate(self, sid, sess, qs, ck):
        err = ""
        if qs.get("err"):
            err = "<p style='color:red'>Lỗi: Bạn chưa nhập email.</p>"
        done = "<p>Đăng ký thành công!</p>" if qs.get("done") else ""
        body = nav_header() + f"""
        <h1>Đăng ký nhận tin</h1>{err}{done}
        <form method='POST' action='/validate'>
          <p><input name='email' placeholder='Email của bạn' aria-label='Email của bạn'></p>
          <p><button type='submit'>Đăng ký</button></p>
        </form>"""
        self._send(200, page("Đăng ký tin", body), extra=ck)

    def post_validate(self, sid, sess, form, ck):
        email = form.get("email", "")
        if not email.strip():
            with LOCK:
                STATE["validation_errors"].append({"email": email})
            return self._redirect("/validate?err=1", extra=ck)
        self._redirect("/validate?done=1", extra=ck)

    def page_invoice(self, sid, sess, qs, ck):
        body = nav_header() + """
        <h1>Hoá đơn INV-2024-118</h1>
        <table border='1'>
          <tr><td>Dịch vụ tư vấn tháng 10</td><td>1.200.000₫</td></tr>
          <tr><td>Phí bản quyền phần mềm</td><td>375.000₫</td></tr>
        </table>
        <p><strong>Tổng thanh toán: 1.575.000₫</strong></p>
        <p>Hạn thanh toán: 15/11/2026</p>"""
        self._send(200, page("Hoá đơn", body), extra=ck)

    # dynamic routes need custom dispatch
    def _dispatch_dynamic(self, path, sid, sess, ck):
        if path.startswith("/page/"):
            try:
                n = int(path.rsplit("/", 1)[1])
            except ValueError:
                return False
            if 1 <= n <= 3:
                self._record_nav(path, sid)
                self._pagination(sid, sess, n, ck)
                return True
        if path.startswith("/chain/"):
            try:
                n = int(path.rsplit("/", 1)[1])
            except ValueError:
                return False
            if 1 <= n <= 3:
                self._record_nav(path, sid)
                self._chain(sid, sess, n, ck)
                return True
        return False


# Patch do_GET to try dynamic routes before 404.
_orig_do_GET = Handler.do_GET


def _do_GET(self):
    u = urllib.parse.urlparse(self.path)
    if u.path.startswith(("/page/", "/chain/")):
        sid, sess, is_new = self._session()
        ck = self._cookie_hdr(sid, is_new)
        if self._dispatch_dynamic(u.path, sid, sess, ck):
            return
    _orig_do_GET(self)


Handler.do_GET = _do_GET


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=18765)
    ap.add_argument("--host", default="127.0.0.1")
    args = ap.parse_args()
    srv = ThreadingHTTPServer((args.host, args.port), Handler)
    print(f"fixture listening on http://{args.host}:{args.port}", flush=True)
    srv.serve_forever()


if __name__ == "__main__":
    main()
