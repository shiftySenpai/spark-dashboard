cd /home/splunk/Apps/spark-dashboard                                         
sudo install -m 755 target/release/spark-dashboard /usr/local/bin/spark-dashboard                                                 
echo 'SPARK_DASHBOARD_ENABLE_LOG_VIEWER=1' | sudo tee -a /etc/spark-dashboard/config.env                                                
sudo systemctl restart spark-dashboard