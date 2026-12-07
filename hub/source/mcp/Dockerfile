FROM python:3.11-slim

WORKDIR /app

#  ベースイメージの OS パッケージを保安更新まで上げる。
#  2026-11-02 の検査で緊急だった openssl (CVE-2026-31789) と
#  perl-base (CVE-2026-13221 / CVE-2026-42496 / CVE-2026-8376) は
#  ここで消える。 上流の python:3.11-slim が更新されるのを待たずに
#  済むよう、 ビルドのたびに上げる。
RUN apt-get update \
 && apt-get upgrade -y \
 && apt-get clean \
 && rm -rf /var/lib/apt/lists/*

#  mcp と fastmcp は版を固定する。
#  MCP 仕様 2026-07-28 への追随でこの 2 つの挙動に
#  合わせ込んであるため、 勝手に上がると認可の経路が壊れる。
#  上げるときは意図して版を書き換え、 ビルドしたイメージで動作を
#  確かめてからマニフェストを差し替える。
#
#  anyio と PyJWT は緊急の指摘があるので下限を上げる。
#    anyio  4.13.0 → 4.14.2 以上  (CVE-2026-63374)
#    PyJWT  2.13.0 → 2.14.0 以上  (CVE-2026-102268)
#  2026-11-02 の最初のビルドでは mcp と fastmcp しか固定しておらず、
#  固定していないものが大きく上がった (実測):
#    starlette    1.0.1  → 1.10.0
#    uvicorn      0.47.0 → 0.54.0
#    kubernetes   36.0.0 → 37.0.1
#    cryptography 48.0.0 → 50.0.2
#  starlette は認可の経路を受け持ち、 kubernetes は k8s_* の
#  ツールが使う。 直したい脆弱性と関係のない変更なので、
#  動いている版に固定し直した。 差分を anyio と PyJWT と
#  OS パッケージだけに絞る。
RUN pip install --no-cache-dir \
    "mcp[cli]==1.27.1" \
    "fastmcp==3.3.1" \
    "starlette==1.0.1" \
    "uvicorn==0.47.0" \
    "httpx==0.28.1" \
    "kubernetes==36.0.0" \
    "cryptography==48.0.0" \
    "anyio>=4.14.2" \
    "PyJWT[crypto]>=2.14.0"

# コードは ConfigMap から mount するので COPY は不要だが、
# ローカルビルドテスト用に残す
COPY mcp_server.py .

CMD ["python", "mcp_server.py"]
